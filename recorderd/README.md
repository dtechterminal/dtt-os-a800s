# recorderd: the recorder (Phase 2)

`recorderd` replaces the stock `cardv` (PLAN §5, phase 2). It records the front camera (IMX415,
4K H.265) and the rear camera (TP9950 AHD, 1080p H.265) into power-safe fragmented MP4 clips,
loops the SD card, detects impacts, protects and hashes Event clips (Incident manifests signed by
the device key), keeps the hash-chained activity log (S11), writes the GPS log and thumbnails,
and serves camweb and shell over a local socket.

Status (19 Dec 2026): everything above the media hardware is built and tested against
simulated hardware (ffmpeg-made H.265 and audio, scripted GPS, G-sensor and power traces). The
SigmaStar backend (`hal::sigmastar`, feature `sigmastar`) has front first light on the owner's
camera: 4K30 H.265 main plus a low-res stream, the stock IQ file loaded, both streams decode
cleanly. The rear (TP9950) delivers frames since the bind fix (CAMERA-ISSUES R7): 1080p at
25 fps, dark because the rear camera is not on the bench. `recorderd run`, the live settings, the picture controls and the burn-in are built
and unit-tested but not yet run on the camera. See [SigmaStar integration](#sigmastar-integration).

## Build and test

```sh
cargo test -p recorderd                      # unit + integration tests (ffmpeg/ffprobe needed)
cargo test -p recorderd --all-features       # adds the S7 encryption test
cargo clippy -p recorderd --all-targets --all-features -- -D warnings
cargo test -p recorderd --features sigmastar # adds the backend's pure parts (burn-in, tuning maths,
                                             # the VENC reader and the cached ring read against
                                             # stand-in MI functions and a model of the memory,
                                             # the exposure runs against a model of libcus3a.so)
recorderd/build.sh                           # the camera binary (sigmastar, glibc 2.30, zigbuild)
recorderd/build.sh --musl                    # static ARMv7 musl binary without cameras (build check)
cargo run --release -p recorderd -- sim --sd /tmp/sd --data /tmp/data --seconds 300 \
    --impact 70:3.0 [--socket /tmp/recorderd.sock] [--powerd /tmp/powerd.sock] [--speed 1] [--start-utc now]
cargo run --release -p recorderd -- recover --sd DIR        # the boot recovery pass on a card copy
cargo run --release -p recorderd -- verify-log --data DIR   # check activity.jsonl
cargo run --release -p recorderd -- ab-crops --in DIR       # side-by-side crops of an ab-test run
```

On the camera (cardv stopped first; recorderd refuses to start while another process has an
MI device open):

```sh
recorderd run [--sd /mnt/mmc] [--data /data] [--socket /tmp/recorderd.sock] [--socket-group G] \
    [--audio-socket /tmp/recorderd-audio.sock [--audio-socket-group G]] [--seconds N] \
    [--gps /dev/ttyS3|none] [--gps-hz 2|5|10] [--gsensor /dev/i2c-2|none] [--sd-quota-mb N] \
    [--no-osd] [--perfd-socket /tmp/perfd.sock|none] [--osd-format argb4444|i8|i4|i4hi] \
    [--writeback paced|kernel] [--tune KEY=VALUE[,...]]   # quota: loop tests in a test folder
recorderd hw-test [--seconds N] [--out DIR] [--no-iq] [--no-osd] [--no-jpeg] [--no-mic] \
    [--rear-display N]                                    # bench capture of every stream
recorderd hw-test --osd-load worst|idle [--osd-format F] [--rgn-bench] [--seconds N]
                                                          # the burn-in's CPU ("Overlay budget")
recorderd hw-test --venc-layout [--seconds N]             # packs against a scan ("NAL units without a scan")
recorderd ab-test [--variants "stock,sharper,night label:id=v,id=v"] [--settle S] [--seconds N]
recorderd mi-probe [--sys-init]                           # read-only MI structure check
recorderd rear-probe [--seconds N] [--i2c BUS[:ADDR]|scan] [--vif]
                                                          # read-only rear presence signals
```

The tests generate their media once with ffmpeg (`FFMPEG`/`FFPROBE` override the paths; default
`/opt/homebrew/bin/ff*`, then `PATH`) into `target/tmp/media`, and check every clip with
`ffprobe -count_frames`.

| Test file | What it proves |
|---|---|
| `tests/power_cut.rs` | A clip cut at every byte of the init segment, at every box boundary and 1–15 bytes either side, at every box midpoint and at 200 random offsets (AAC, PCM, and hev1 video-only variants) is repaired to exactly the last complete fragment, parses cleanly, and ffprobe decodes every kept frame. Zero-filled tails (FAT size updated before data) are cut. An Event clip cut mid-fragment by a power loss gets its Incident manifest completed from the journal at the next start; dtt-core's verifier accepts it. An Event clip (protected mid-way, protected from its first byte, and synced only every third fragment) is cut after every step of the card writer (create, write, sync, journal create, journal append; `SimStorage::on_step`), with exactly the synced bytes, with a torn unsynced fragment and with a torn last journal line: at every step each journal line names bytes that were synced before it, and every cut ends at the next start with a signed manifest that kept the journal's hashes and that dtt-core's verifier accepts. A journal that is lines short because the hasher was behind at the cut is completed the same way, the missing fragments as `catch_up`. Since the clip set syncs in one burst (S08): the card writer's steps of a set in the loop and then protected are the front's file, the rear's, the low-resolution file, then the journal lines, with every fragment of the front once protected and every second one before; no file syncs on its own count while the front records, no file ever has more than two fragments written and not synced, and the rear's Event clip, which the front's bursts sync, is cut at every step with the same result as the front's. With the low-resolution stream's fragments cut before the front's at the same instant, the low-resolution file of a protected set is still synced by the bursts only (every second one), never alone. |
| `tests/hash_off_engine.rs` | Incident hashing off the engine (S04). With a hasher slowed to 16 MiB/s against 24 one-MiB fragments it never holds more than its 8 MiB, the fragments that did not fit are read back, and the manifest has every fragment and verifies. A fragment that missed memory does not send the following ones to the card. A fragment larger than the whole budget (10 MB, a front second at 80 Mbit/s) is hashed from memory when the hasher holds nothing, the whole-file hash with it; it is then the only thing held, and a fragment that comes meanwhile is read back. After `cancel_file` returns (24 rounds against a running hasher and card writer) neither the journal nor a manifest is written or made again; a line that comes late never makes a journal, and a job cancelled before the card writer came to its journal makes none; lines wait for the clip's sync and go in one append; a clip protected again after a cancel is hashed again. In a simulation with the hasher at 1 MiB/s and a 256 KiB budget no engine input waits for it (slowest under 250 ms on a loaded host; a few ms alone), both kinds of fragment are in the manifest and it verifies; Not an event while the hasher is behind leaves no journal and no manifest. `tests/format_after_event.rs` formats the card after an Event with the hasher behind: the simulated card refuses a format while any file under it is open, as `umount` does; nothing from before the format is on the card afterwards and no journal or manifest comes late. |
| `tests/fragment_writev.rs` | Fragments written with `writev` from the buffers they were collected in (S14). The clip writer from before S14 is kept in the test as the reference (its fragment cut and its `fragment()`), and each case carries the SHA-256 of the file the code before S14 wrote of the same stream. At 30 and 60 fps, without audio and with PCM and AAC, the file is the reference's byte for byte, with the card work in line and on the card-writer thread; a 60 fps fragment with audio (77 buffers) takes two `writev` calls and a 30 fps one (47) one, none cut short. That is with the write-back left to the kernel; every case runs paced as well (S15), where the file is the same and a fragment takes at least one call a slice of 1 MiB and at most one more for each slice after its first than its buffers alone would. Every journal line and the whole-file hash of a clip hashed from its first byte (from memory), and of one protected mid-way (the part before from the card), are the SHA-256 of the reference's bytes, and dtt-core's verifier accepts the manifest. Over 400 random runs `fragment_parts` (the head and the buffers) and `fragment` (one buffer, live view) are the old `fragment()` byte for byte. Unit tests in `writer.rs`: a file that cuts vectored writes short (at every buffer boundary, a byte either side of one, at most 1 to 200 bytes a call, any number, every other call interrupted) ends up with the same bytes for 0 to 300 buffers, no call is given more than 64 buffers or an empty one, and a write that takes nothing or fails part-way is the write's error. An ignored test prints what the cut costs on the host. |
| `tests/paced_writeback.rs` | Paced write-back (S15). The same recording (a protected clip set, the cut to the next set, a set of the loop's) with the card writer pacing, with the write-back left to the kernel, and paced on the card-writer thread leaves the same clips byte for byte, and the card writer's creates, writes, syncs and closes come in the same order, so a power cut keeps the same bytes. `pipeline.writer.writeback.mode` names the setting in every status; the detail has the slices, the waits, `max_held_bytes` and `wait_errors`, and `writer.vm` the six `vm.dirty_*` values. Unit tests in `writer.rs`, with real files and fragments of 3.5 MiB, 1.2 MiB and 40 KiB in three clips, on the card-writer thread and in line: never more than two slices are on their way and at most one once a fragment is in, a wait is for the oldest range and never for the newest, every range is whole pages and no page is asked for twice, `max_held_bytes`, `wait.n` and `slice.n` are what the steps say, and with `kernel` the writer starts and waits for nothing. The pacing rule alone over 20,000 ranges of three files, with syncs between; slices that end anywhere in a buffer, against a file that takes three bytes a call, leave the same bytes and count each buffer once. A wait that fails (a test seam: the host's page cache does not fail) fails the clip its range is in as `write`, whether that clip's own fragment or another clip's found it, the clip's later ops are skipped and the other clips are written whole. `supervisor/tests/recorder.rs` runs the launcher's lines for `writeback=` and `vm_dirty=` against a stand-in for `/proc/sys/vm`: the four pairs, other limits in KiB, the last line of a key, and 13 values that are not taken. After the review of S15: `storage.rs` models a card writer with paced write-back and every stream at its default ceiling on a card of 12.5 MB/s and on one of 9.4 MB/s, and `slow` is said at no moment of a minute nor at a start with video waiting (3 s and 2 s of it), where the line of before S15 says it all the time; a stall of 2.5 s on the faster card is not slow either; a card that takes 7.0 MB/s is, and so is a card for as long as it drains a stall it needs most of 10 s to make up for (5 s on the faster card, 1 s on the other). In `writer.rs`, with a test seam that holds every wait for the card: one second of every stream at the ceilings, none of it syncing, stays in the paced queue's count whole (2 MiB of it with the kernel) and leaves the kernel arm's queue, and the paced budget is larger by at least that second; with each request to the card taking 20 ms, `writeback.start` has every request and `slice`, `start` and `wait` together are the `write`; a backlog period runs from the first byte that waits to the empty queue. `Writeback::for_run`, `--writer-mb`, the preflight's line for pacing under a ratio, and `RECORDERD_SIM_WRITEBACK` stopping at a value it does not know each have a unit test; the status fields are checked in this file and in `loop_storage.rs`; `supervisor/tests/recorder.rs` runs the launcher's lines for `writer_mb=` (eight values taken, twelve not). |
| `tests/d18_rear.rs` | D18: rear signal loss is a reported fault (event, activity log, `cameras.rear.state = no_signal`, channel restarts every 5 s) that recovers by itself while the front keeps recording; heat steps 0–3 and parking set both channels, the rear never below 15 fps or 0 bit/s; only a whole-camera stop stops the rear, and no setting or command switches it off. In reverse (S08): while the front gives no frames the rear leads the clip set and syncs every second fragment of its own, the front's bursts take it along again when the front is back, and from the moment the front falls silent the rear's file is synced at once (`writer.bursts.leader_silent`, 250 ms of silence), two fragments ahead of where its count and the grace would have, in the loop and in a protected set alike, and then by each fragment (protected) or every second (loop) of its own. |
| `tests/rear_presence.rs` | R19: with no rear camera on the cable no rear clip is written and the rear is `absent`; unplugged, the rear clip closes after 2 s (a 1 s glitch changes nothing), stills are refused, `rear_lost` is said once, and the rear comes back with a new clip set about 1 s after the decoder locks (`rear_back`); a camera plugged in later joins the open set; a rear picture records whatever the status says (guard); with no status reads the rear records as before. No fault, no restart, no error event. Live view of a rear that is not on the cable is published as before: a viewer joining then has the cached GOP at once. |
| `tests/e2e_sim.rs` | Loop recording with audio, impact → Event, Mark this moment, Not an event, thumbnails, GPS log lines, signed manifests verified with the device key (the one in camweb's directory, also where a recorder of before had its own; one that camweb replaces during the run signs from the next clip set on, and a manifest begun before is signed with the key it names), events on the bus, activity log verified, tampering detected. |
| `tests/background_recovery.rs` | Card recovery on its thread while recording, and at a clean stop that comes first; a clean stop with an Event clip still to be read back does not wait for it, and the next start signs the clip. |
| `tests/marked_ev.rs` | A marked moment is an `EV` set with the reason `marked` (no `MK` file on the card); Not an event refuses ids that are no clips, whatever the string, and more than 500 of them. A clip that a power cut left under two names, in `Event` and in `Normal`, is a protected one by either: Not an event leaves it, a mark moves nothing over it, a delete is refused without `include_protected` and takes both names with it, and what only `Event` has of the clip (thumbnail, manifest, low resolution). |
| `tests/off_engine.rs` | Not an event, delete, a photo and a mark of an older time do not hold the engine. The simulated card stands still, over a change of clip set, while Not an event for 30 clips, a delete and a photo are asked for: no frame is lost, nothing is answered before the card moves, and then every answer, event and log entry is right. A set that is being written goes back to `Normal` whole; a mark behind Not an event protects it again, in memory and on the card; a file that cannot be moved keeps its name and its frames; two requests for one set are answered in turn, and the second does not release what a mark protected after it; one clip at most is with the card writer; a stop finishes the requests, a format and a pulled card answer them. |
| `tests/card_names.rs` | Incident journals whose clip is torn, gone, unreadable or another camera's, and one deleted while it is hashed. Renames are played on a model of a FAT card (a rename without a sync of the file leaves an empty entry), with a cut after every step of a protect, of completing a move and of signing. |
| `tests/moments.rs` | A marked moment protects the clips of its own time: one 130 s ahead only the set it falls into, one far ahead (milliseconds for seconds, any number) is refused, one with no clip is `not_found` and not in the list. A clip of this drive that is not in memory any more, and clips from before this start, are found on the card, moved and signed, and the time after the last clip of a drive finds none. |
| `tests/activity_full.rs` | `/data` full (a limit on the size of files, which cuts a write in the middle of a line): the recorder starts and records, the status says why the log has no entry, and the chain goes on whole once there is room. |
| `tests/card_errors.rs` | A write that really fails (the clip's descriptor is replaced with one that cannot be written): one failure costs the front about a GOP and starts the next clip set early; a front that fails every write starts a clip set every 10 s and records again when the card does. `sd.state` is `error` while the front fails, though the rear is written, and goes back by itself; the activity log has one `fault` entry for all of it. |
| `tests/loop_storage.rs` | Oldest-first deletion keeps the 64 MB floor and never touches Event clips; a card with only protected clips left stops recording with `loop_ok: false` and a `low_space` event; a slow card shows in `write_latency_ms`, `sd.state: slow` and a `slow_writes` event. A loop pass on 1,400 clip sets and stock and own Parking, Lapse and Event sets beside them lists names and sizes no file (a counter in the one place `storage` sizes a file, and a card that counts how often it is asked for its space: once, and once per deleted set), and opens only the files whose head decides whether the loop may delete them (a second counter: the stock Parking and Lapse sets older than the set that goes, never an Event or a `Normal` one); what it freed is the card's own figure. The reserve: with 5 % of the card above what the recording needs, each pass deletes one clip set until it is reached and the later passes list nothing; with a quota it is 5 % of the quota; when only protected clips keep the card short of it, recording goes on with `loop_ok: true` and no `low_space` event, the card is listed once per clip set and not with each 10 s pass. A deletion for the reserve leaves ten minutes of closed loop clip sets: a full card whose other files leave less than 5 % free keeps every set it has just recorded, and one with 12 old sets gives up two and keeps ten, says so in `pipeline.loop` (`reserve_held`, `keep_sets`, `loop_sets`) and once in the activity log; space the recording itself needs is still taken from the oldest set. `sd.protected_bytes` is sized after a change (a mark, the protected clip's close, its manifest) and otherwise once a minute, not with each status. |
| `tests/ipc.rs` | The reference client for camweb (framed mode: hello, status with and without `detail`, subscribe, live view of the front and of the rear assembled into fMP4s that ffprobe plays, stills with ETags, settings, mark, delete of an open file, heat) and for shell (line mode). A request over 128 KiB is refused; connections that send nothing, or half a request, are closed after 10 s and give their places back, while one that has asked before may idle. `lab_card_stall` and `lab_tune` are `unavailable` unless the recorder was started for a bench run; then `lab_tune` shows every switch with the counters and sets a list whole or not at all. A viewer that joins in the middle of a GOP, while the publishing thread is held, gets meta, init and the 13 access units since the key frame at once for each camera, goes on without a hole, and its fMP4 plays. |
| `tests/powerd.rs` | Against a stand-in powerd: heat steps and parking from powerd's `subscribe`, and `prepare_shutdown` answered with `ready` within the deadline, after every file is closed and playable. |
| `tests/slow_card.rs` | CAMERA-ISSUES R20 regression: marks, a gsensor protect and a card that is slow in two windows, with the card writer thread and a small writer budget. The card is slow in the recording's time (a write is held for 4.8 s of it, and takes 400 ms of real time for the instruments) and keeps up with everything outside the windows, so what is dropped does not depend on the test host. No engine input waits for a held write: the recording's clock goes on between inputs only, so one that waited would stop it; nothing is dropped before the first window, and the clip set that starts after the second has all three files with every frame; drops are whole GOPs, low-resolution first, counted per stream and reported; every file passes a test-side reference-chain check (a frame follows the previous one or starts a later GOP) and decodes without one ffprobe error; the protected sets' manifests verify and the clean-stop mark is written after the writer drained. Every status has the writer's `write` and `fdatasync` times apart and the frame ledger's equation for every stream (fed = written + in flight + not recorded + dropped, nothing unaccounted); with `detail` each term has its reasons, they add up to it, and the ledger's writer drops are the per-stream counters; after the stop nothing is in flight and what the ledger calls written is the number of frames in the files. The card writer's queue carries card work only (S08): with a JPEG encoder that takes 1.5 s per thumbnail, and with a still request holding the encoder, neither of which ends before the test has looked, the engine comes to the look, a barrier returns and all the video so far is on the card; the encodes ran on the `thumb` thread, nothing is dropped, and both thumbnails are on the card under their clips' names. No limit on the time of a card op or an engine input: that is the test host's disk. With an encoder the test holds until it lets go: a barrier returns with both just-encoded thumbnails whole on the card, Not an event moves them to `Normal` with their clips and leaves nothing in `Event`, and a `prepare_shutdown` stop writes neither. |
| `tests/feed_gop.rs` | R20: an engine that stalls 250 ms of every 300 ms makes the feed threads drop at the queue; what reaches the engine is whole-GOP prefixes per stream, the low-resolution stream drops first, and the per-stream counters match; the feeds' own counters (`ledger::FEEDS`) hold every frame taken, and the ledger's queue drops are those counters. |
| `tests/feed_ledger.rs` | The frame ledger on the camera's path (`run_threads`: real feed threads, the queue, the engine, the card-writer thread, in real time). A stream that leaves a frame number out, one whose frame number never moves (`seq: "unknown"`) and one that withholds a frame (a step in its presentation times, at the feed and in its file) are each reported; ring high-water marks and capture latency are counted per stream; every frame is written or named; the `frames LOST:` line at the stop names the two frames the encoders left out; written equals the frames in the files, which all decode. A live viewer of each camera, subscribed at the engine's hub, gets every access unit the feed of that camera's live stream took, and `pipeline.live` counts as many. |
| `tests/live_from_feed.rs` | Live view from the feed threads (S05), on real feed threads and the simulation's streams in real time. With an engine that stalls 250 ms of every 300 ms and a queue that drops GOPs of the front low stream, a viewer of each camera still gets every access unit in order, each before the source hands out the next and seven during every stall, half of them within half a frame period of the source (under 1 ms on the development Mac). A viewer that joins mid-GOP while the stream is stopped has the parameter sets and the GOP so far at once, goes on with the next frame when the stream does, and what it got plays. |
| `tests/feed_errors.rs` | Feed threads never end on an error of their source (`run_threads`, real time). Streams whose reads fail every few calls, as a failed `MI_VENC_GetStream` does, and a microphone and a G-sensor that fail too, still deliver everything: every error is counted per feed (`pipeline.feed_errors`), the engine's pipeline line names the feeds, the counts and the newest error, the ledger explains every frame, and written equals the frames in the files. A source that only fails is called at most 20 times a second, the engine is told once a second, and its feed thread ends when the queue is gone. |
| `tests/d18_rear_feed.rs` | D18 on the camera's path: the rear channel dies at 3 s, so every read of it fails. The engine reports the fault once and restarts the channel; the rear's feed thread is still there, delivers again, and the rear records into the next clip set. The failed reads are counted (at most 20 a second) and named in the pipeline line; every file decodes. Before, the first failed read ended the thread and the rear recorded nothing more until the reboot. |
| `tests/feed_rear_absent.rs` | R20 with R19: a rear camera that is not recorded still reaches the engine without `engine_batch_ms` (the picture guard counts its bytes), but uses none of the queue budget, makes no other stream drop, and what the queue cannot take of it is not counted as a drop: the ledger counts it as not recorded, never as lost. |
| `tests/engine_batch.rs` | `engine_batch_ms` ("Engine in batches"), with batches of a minute so that nothing is a matter of milliseconds: an input that rings nobody stays in the queue and goes in front of the next one that rings. Answered at once: every socket command, also those that take several steps of the card writer (photo, mark of an old time, Not an event for 4 clips, delete of 8, format), powerd's heat step, ACC and `prepare_shutdown`, PMU and card events, a power loss, the fix that sets the clock, the tick, every presence read, and a queue that holds 4 MiB. An impact under way ends the batches until it is reported. 20,000 commands, each sent 0 to 25 us after the answer to the last, lose no ring. A sender whose queue is gone rings nobody. |
| `tests/engine_batch_ends.rs` | SIGTERM ends a batch at once; without a bell the engine wakes for each input, for good. |
| `tests/rear_kept.rs` | `engine_batch_ms` with a rear that is not recorded: without the switch its frames reach the engine; with it they stay in the feed once the engine has found no camera, counted for the ledger (`kept_in_feed`) and for the picture guard, which finds the camera by them; a frame that ends a rear fault reaches the engine, and so does every one from the first presence read on that finds a camera. |
| `tests/rear_behind.rs` | `engine_batch_ms` and an engine that is behind its queue: at its start with the camera on the cable, with a camera plugged in meanwhile (and a last read that says there is none), and with one only the picture guard finds. The rear's clips hold the same frames as without the switch, with no gap and every reference. |
| `tests/mic_unsaved.rs` | `mic_idle` and a setting that cannot be saved: the microphone follows the setting in use, by a patch and by the factory reset. |
| `tests/batched_run.rs` | `engine_batch_ms=100` and `mic_idle=1` on the camera's path (`run_threads`, real time): every front frame is in a file, a rear plugged in twice is recorded each time, no drop, no gap, ledger `ok`; the engine makes at most ten passes a second and one per ring. The microphone is read with sound on, and with sound off without the switch; with the switch it is not read while sound is off (`feeds.audio.state` `idle`), and read again at once when the setting or the switch changes. |
| `tests/feed_read_mode.rs` | `pipeline.feeds.<stream>.read` from the feed's start ("Cached ring read"). Four sources that deliver nothing (as the rear source does while the rear camera has no channel): right after `start_media_feeds` each stream shows the read its source was asked for (`verify`, `cached`, and `direct` for a source without a ring), whether the cached mapping is there, and the ring's size, with `fed` 0. Before, all four read `direct`, `false` and a ring of 0 bytes until a first access unit or error. |
| `tests/stamp_speed.rs` | The stamp's speed follows every GPS fix: a fix whose speed reads differently on the stamp goes to the backend between the once-a-second frames, a fix that reads the same does not, nor any while not recording or with the speed off. |
| `src/hal/panel.rs` (unit tests) | The panel's video path against a recorder of the chain's calls (CAMERA-ISSUES R18): 1000 layout changes at the default rates bind and unbind nothing, `sleep` and back is one call each, a front or rear restart unfeeds and feeds, the rear switches only its overlay channel, stall reports. The rates of `display_fps` and `display_off_fps`: each layout has its own, a call only when the rate changes, a switch set while recording counts at once (or after the restart under way), the rear's feed follows `display_fps` and no layout, a bind that fails at a lower rate and a stall there end at 30 until a switch changes, and nothing is bound during the stall. |
| `tests/encryption.rs` | S7 prototype: round trip, cut files open to a playable prefix, tampering, reordering and record transplant are detected. |
| `hal/sigmastar/pace3a.rs` (unit tests, feature `sigmastar`) | The exposure runs against a model of `libcus3a.so` in virtual time: its lock (a callback that takes it fails), two slots, statuses, init and release, settings lost while not initialised. `off` looks nothing up; an install changes no result; one that fails at any call, gets no frames or is stopped leaves the vendor's; `filter`'s ten and 30th; in steady light exactly every third AE and every sixth AWB; a change brings every frame back at once, a drift under 2 % a step too; two more runs after new values; a setting in every phase reaches the algorithm, one made while no frames come as soon as they do (also by the real thread); nothing is parked before the first settings; the guard, a refused switch, a front without frames, a library started anew; 24 front restarts release what was started exactly once; the pacer thread ends. |

## Architecture

One engine thread owns all state; everything else talks to it through one bounded queue
(`runner::queue`, 4096 inputs and at most 16 MB of media, about 5 s of every stream at 4K30).
On the camera the card I/O itself (clip writes and syncs, Incident journal lines, protect
renames, thumbnail files, photos, the GPS log, loop deletions, Not an event, deletes, the
`protected_bytes` scan) runs on the `card-writer` thread, in the order the engine queued it (`writer.rs`, CAMERA-ISSUES R20), so a
slow card never holds up the engine, live view or commands. Its queue carries card work only:
a thumbnail's JPEG is encoded on the `thumb` thread, and only its bytes are queued ("The card
writer's queue: card work only"). On the camera the video and audio feeders start right after the bring-up,
before the engine opens, so the encoders are drained from their first frame and the start-up
costs no frames (CAMERA-ISSUES R12). Live view does not go through the queue or the engine: the
feeder of each camera's live stream publishes it ("Live view from the feed threads").

| Thread | Work |
|---|---|
| source feeders: `venc-front-main`, `venc-front-low`, `venc-rear-main` (`venc-rear-low`), `audio-in`, `gps-in`, `motion-in`, `pmu-in` | block on the HAL, push inputs; video and audio are dropped (counted per stream) if the queue is full or holds 16 MB of media (8 MB for low-resolution streams), whole GOPs at a time (`pipeline.rs`), never blocked. The video and audio feeders count what they take (`ledger.rs`). The feeder of each camera's live stream (`venc-front-low`; `venc-rear-main`, or `venc-rear-low` where the backend has one) converts each access unit for live view and publishes it before it offers it to the queue (`live.rs`). An error of the source never ends a feeder: it is counted, the engine reports it, and the source is called again 50 ms later ("Feed errors and channel restarts"); a feeder ends only with its source or with the queue |
| `tick` (`runner.rs`) | one tick a second into the queue; every 10 s the per-thread CPU table (`sampler.rs`) |
| `pace3a` (`hal/sigmastar/pace3a.rs`) | only with `ae` switched on: switches the vendor's exposure and white balance runs off and on in steady light, about 20 wakes a second; asleep otherwise ("Exposure runs") |
| `preflight` (`preflight.rs`) | once at the start: reads what the system is set to, logs the preflight line, and after the bring-up the kernel-thread line; then it ends |
| engine (`engine.rs`) | wakes for each input, or with `engine_batch_ms` for a queue's worth at a time ("Engine in batches"); muxing, clip sets, rotation, loop decisions, events, protection, status; queues every card operation and, behind a protected fragment's write, its hasher job with the same buffers (no SHA-256 on this thread); at a fragment cut it builds the `moof` and the `mdat` header and copies no sample ("Fragments: one `writev`, no copy at the cut"); drops whole GOPs from the files when the writer holds `writer_bytes` (64 MiB with paced write-back, 32 MiB with the kernel's; low-resolution streams three quarters of it) |
| `card-writer` (`writer.rs`) | every write, fsync, rename and delete on the card, in order; a fragment goes to the kernel with `writev` from the buffers its samples were collected in, 64 a call; a clip set's files are synced in one burst behind the leading stream's fragment (front, rear, low-resolution, then the journal lines); a loop pass reads the card's free space and, only when space is short, lists names; hasher jobs are passed on after the writes queued before them, with the fragment's buffers while the hasher holds under 8 MiB; Incident journal lines, appended once the bytes they name are synced; I/O priority realtime 4 (best effort 0 if refused). Simulations run it in the engine thread unless `SimSpec::writer_thread` |
| `thumb` (`thumb.rs`) | the hardware JPEG of each clip's thumbnail, under the lock the phone's still requests share; hands the bytes to the engine, which queues their write; nice 10. Simulations with the card work in line encode where the clip is opened |
| `hasher` (`incident.rs`) | SHA-256 of every protected fragment, from memory as it is written or read back from the card (fragments from before the impact, and those that did not fit in memory), whole-file hashes, manifest signing; opens a clip only for one read turn; best-effort 7 I/O priority, nice 10 |
| socket (`ipc.rs`) | one thread per connection (max 16); a live viewer's thread reads from the hub in `live.rs` (GOP cache, at most 4 viewers per camera) and builds that viewer's fragments |
| powerd client (`powerd.rs`) | heat steps, parking and ACC from powerd; the shutdown handshake |
| rear presence (`presence.rs`) | every 500 ms, the rear decoder's status word (`MI_SNR_GetAnadecSrcAttr`, one I2C read in the driver) into the queue |

Modules: `hal` (traits, `sim`, `sigmastar` stub) · `h265` (NAL, parameter sets, SPS) · `mp4`
(write/parse fMP4) · `clip` (one file) · `recovery` · `storage` (names, sets, loop, latency) ·
`incident` · `activity` · `gps` · `gsensor` · `settings` · `policy` (D18 rates) · `identity` ·
`live` · `ipc` · `powerd` · `presence` (rear camera on the cable) · `runner` · `bell` (wakes the engine between two batches) · `writer` (card I/O thread) · `thumb` (thumbnail encodes off the card writer) · `pipeline` (GOP-aligned
drops, stall telemetry) · `ledger` (frame ledger, feed counters) · `sampler` (per-thread CPU) ·
`preflight` (system settings at the start) · `labrestart` (forced restarts, bench runs) · `tune` (switches for the CPU work) · `simulation` · `sys` (fsync, ioprio, nice, statvfs,
`/proc` readers) · `crypto` (S7, feature) · `timefmt`.

### Drops and stalls (CAMERA-ISSUES R20)

- **GOP-aligned drops.** Wherever media is dropped (the engine queue, the writer budget), a
  stream keeps each GOP as a prefix: after its first dropped access unit, the rest of the GOP
  goes too, up to the next key frame that fits; a key frame that does not fit takes its whole
  GOP. No file and no live viewer gets a frame whose reference was dropped. Low-resolution
  streams have half the budget, so they go first. Audio frames stand alone; both tracks keep
  their presentation times, so audio and video stay in sync across a gap (the frame before a
  gap is shown for its length). Live view is published by the feed threads, before the
  queue and the writer budget: neither a slow card nor a busy engine reaches the live
  picture, and a GOP the queue drops is still shown ("Live view from the feed threads").
- **Telemetry.** `status` carries a `pipeline` object (not an API.md section; camweb's
  diagnostics bundle keeps it in `recorderd.json`): `dropped` per stream (`queue_aus`,
  `queue_gops`, `writer_aus`, `writer_gops`) and `dropped_aus`; `queue` and `writer` bytes,
  high-water marks and budgets; the writer's op count, slow ops (≥ 150 ms) and slowest op
  (`write rear-main` includes its fsync, `protect` the renames and directory syncs), and
  apart from that the `write` and the `fdatasync` of every fragment (`writer.write`,
  `writer.sync`: `n`, `mean_ms`, `min_ms`, `max_ms` and the bucket bounds the 95 % and 99 %
  quantiles stay under; a fragment's `write` is all the `writev` calls it took and, with
  paced write-back, the waits for the card between them), who paces the write-back
  (`writer.writeback.mode`, "Write-back paced by the card writer"), and how
  the fragments synced (`writer.bursts`: `n` bursts, the `files` they synced, `alone`,
  the fragments that synced their own file because no stream led, and `leader_silent`, the
  files synced at once because the leading stream had given no frame for 250 ms); the
  loop's last pass
  (`loop`: `need_bytes`, `reserve_bytes`, `free_bytes`, `passes`, `listings`, `deleted`,
  `deleted_for_reserve`, `reserve_waits`, and `reserve_held` with `keep_sets` and
  `loop_sets` when the card is held short of its reserve); the engine's slow inputs (≥ 150 ms) and slowest input named by input and step
  (`tick/status`, `mark/protect`, `video/close_writer`, …); `last_clips` per stream (frames
  written against expected, gaps, longest gap); `impacts_in_perf_run`; `last_report`; `activity_error` (why the activity log's last entry is lost; null when it is not); the
  frame ledger's equation per stream (`ledger`, below); `hasher`, what the Incident hasher
  hashed from memory and from the card ("Incident hashing: the hasher and the journal");
  and `feed_errors`, per feed thread the failures it met and went on from ("Feed errors and
  channel restarts"). The instruments' tables come only with `{"op":"status","detail":true}`.
- **Report line**, at most every 10 s, on stderr (the log store keeps it), when anything was
  dropped, an input took the engine 150 ms or more, impacts went unprotected in a
  performance run, or a feed's source returned errors:
  `recorderd: pipeline uptime 692-702 s: dropped 120 rear-main AUs (4 GOPs) at the queue, …;
  3 engine inputs over 150 ms, slowest 2710 ms in tick/status; card writer: 5 ops over 150 ms,
  slowest 1800 ms in write rear-main; high water: queue 16384 KiB, writer 12288 KiB`, and
  after a period with feed errors it ends in
  `; feed errors: 3 rear-main (MI_VENC_GetStream failed: 0xa0022008), 1 gps (…)`: the
  feeds, how many each, and the newest error's text.
- **Clip close.** A file that closed with frames missing logs
  `recorderd: clip Normal/Back/NO…B.mp4: 1040 of 1450 frames written (410 missing, 44 gaps,
  longest 2720 ms)` (expected = the span at the file's median frame interval, so a heat
  step's lower frame rate is not counted as missing).
- **Performance runs.** While perfd's feed (followed for the performance card) says a test is
  armed or timing, or a lap session waits or times, a driving impact under 2.0 g (the `low`
  sensitivity) is counted but not protected: launches and hard stops set the G-sensor off at
  the higher sensitivities, and every protect costs card work. Marks always protect. Without
  the card's feed (`burnin_performance` off) the threshold is unchanged.
- **Rear camera absent (R19).** A rear that presence says is not recorded still reaches the
  engine (the picture guard needs its bytes), but it is exempt from the queue budget, and it
  is gated before the writer budget: it uses neither, makes no other stream drop, and what
  the full queue cannot take of it is not counted as a drop. Its feed publishes it for live
  view like any other. `close_rear` and the rear's
  next clip after a reconnect go through the card writer like any other clip.
- **Two I/O modes in tests.** Simulations do the card work in line by default
  (deterministic, results at once); `RECORDERD_SIM_WRITER_THREAD=1` runs them all with the
  writer thread as on the camera (and a budget that never drops at simulation speed). CI
  runs the recorder suite in both modes. Tests that read state mid-run call
  `Engine::writer_barrier` first. `RECORDERD_SIM_WRITEBACK=kernel` runs them all with the
  write-back left to the kernel (the path kept for comparisons on the camera, "Write-back
  paced by the card writer"); CI runs the suite that way too. The variable takes `kernel`
  and `paced`; any other value stops the run, so a mistyped one cannot pass as the paced
  suite run twice.

### Instruments

What the pipeline measures about itself, so a change to it can be compared with the state
before. None of it changes what is recorded. The ledger and the preflight are in the log.
`status.pipeline` has two sizes, because camweb asks for the status every 2 s and the engine
thread builds the answer:

- every `status` carries what is cheap: the old fields, `writer.write` and `writer.sync`
  without their buckets, `writer.writeback.mode`, `writer.busy` (what `sd.state: slow` is
  judged by: `share`, `slow_above`, `slow_reports`; "Storage"), and `ledger` with the equation's six figures per stream (`fed`,
  `written`, `in_flight`, `not_recorded`, `dropped`, `unaccounted`), `ok`, `lost`,
  `lost_lines` and `last_line`, and `feed_errors` with one number per feed thread;
- `{"op":"status","detail":true}` adds the tables: the buckets (`le_ms`) and
  `writer.slowest_by_kind` (`create`, `write`, `sync`, `close`, `journal`: the journal
  appends that went with one op, `loop`: a loop pass, `thumbnail`: the write of a
  thumbnail's bytes, `run`: the other tasks), `thumbs` (the thumbnail helper: `asked`,
  `encoded`, `failed`, `dropped`, `pending`, `slowest_encode_ms`), `writer.writev` (the `writev` calls and buffers
  the fragments took), `writer.writeback` (the slices, the requests to the card and the
  waits of the paced write-back) with `writer.vm` (the kernel's dirty limits as they are
  now), `writer.backlog` (how long media waited in the card writer's queue without a
  break; "Write-back paced by the card writer") and `engine.steps` (every named step of the engine with its own
  times; both in "Fragments: one `writev`, no copy at the cut"), the
  ledger's reasons and `file_pts`, `feeds`, `feed_last_errors`, `live`, `threads` and
  `preflight`.
  camweb asks for it once per diagnostics bundle (`recorderd.json`); `recorderd run`'s
  report at the end has it.

Measured on the development Mac (release build, a simulated run, a 25-thread table): the
short form takes 27 µs to build (4.5 µs of it the ledger) and 8 µs to serialise (1.5 kB; the
fields from before the instruments alone serialise in 4.3 µs, 0.9 kB); the long form 82 µs
and 38 µs (7.2 kB). `feed_errors` came after that measurement: at most eight small numbers
more in the short form, about 0.1 kB, not measured again; so did `writer.writev` and
`engine.steps` (S14), about 0.9 kB more in the long form only. Nothing here has been run on the
camera yet: what it costs there is an estimate (roughly 15 to 20 times the Mac's figures).

- **Frame ledger** (`ledger.rs`, `pipeline.ledger`). Per stream and boot, every access unit
  a feed thread took (`fed`) is in exactly one place:
  - `written`: its fragment's `write` returned;
  - `in_flight` (detail `in_flight_at`: `queue`, `fragment`, `writer`): on its way to the
    card;
  - `not_recorded`, by design and never a loss (detail `not_recorded_by`): `not_recording`
    (recording off, no card), `rear_not_recorded` (no rear camera on the cable), `no_file`
    (the stream has no file in the clip set yet and starts at its next key frame),
    `queue_full` (a frame of a rear that is not recorded met a full queue), `kept_in_feed` (the
    same with `engine_batch_ms`: its feed did not send it; "Engine in batches");
  - `dropped`, each a loss with a name (detail `dropped_by`): `queue` and `writer` (the GOP
    gates), `params_rotate` (new parameter sets closed the file), `fault` (after a stream
    fault, until the stream joins the next clip set), `write_error`, `write_failed` and
    `clip_lost` (card errors).

  `unaccounted` = fed − written − in flight − not recorded − dropped must be 0: anything else
  is a frame no counter explains. With the detail: `lost` = dropped + |unaccounted|,
  `params_changed` counts parameter-set changes, and `file_pts` is the continuity of the
  presentation times of what went into the files, clip seams included (`gaps`, `missing`,
  `seam_gaps`, `back`, `rate_changes`, `max_ms`). No count from the encoder exists to compare `fed` with, so what
  an encoder itself left out shows as a gap in its frame numbers or a step in its times
  (below).

  Every 30 s and at the stop one line goes to the log. Per stream it gives the totals since
  the start as the equation they satisfy, then this period's losses by name (the figures
  below are from simulations):
  `recorderd: frames ok uptime 150-180 s: front-main 5400 fed = 5370 written + 30 in flight; front-low 5400 fed = 5370 written + 30 in flight; rear-main 5400 fed = 5370 written + 30 in flight; audio 2813 fed, 0 dropped; lost since the start 0`,
  or, when in those 30 s a frame was dropped, left out by an encoder or unexplained, or a
  file got a gap in its presentation times:
  `recorderd: frames LOST: uptime 180-210 s: front-main 6300 fed = 5613 written + 30 in flight + 657 dropped (now: 419 writer) [0 left out by the encoder, 3 gaps in the files, 0 at a clip seam]; …; lost since the start 2333`.
  At the stop (`at stop, uptime …`) the writer has finished first, and anything still on
  its way counts as lost. Gaps are not judged while the frame rate is lowered (a heat step,
  parking). The merged simulation has no feed threads: there `fed` is what the engine
  received (`from_feeds: false`).
- **Feeds** (detail, `pipeline.feeds.<stream>`; counted by the feed threads, atomics only). `state`
  (`running`, `retrying` after an error of the source until its next frame, `idle` while the
  microphone is left unread (`mic_idle`), `ended`,
  `closed`), `fed`, `bytes`, `errors` (errors the source returned; each call was made
  again); `ring.max_bytes` and `ring.max_frames`, the most the encoder's
  ring held when the feed looked (`MI_VENC_Query`), against `ring.capacity_bytes`
  (4,147,200 for the 4K channel); `mi_errors` (`get_stream`, `release_stream`); `reopens`,
  the times the source got a new descriptor after losing one (once per channel restart,
  and after an MI error); `duplicates`, access units left out because the encoder handed
  the one before out again; `empty_wakes`, wake-ups that brought no frame; `read`, the copy
  out of the encoder's ring: `copied_bytes`, `copy_ms`, `copy_mb_s` (of the copy alone),
  `scan_ms` (finding the NAL units and writing their lengths), and how the ring is read: `mode`, `cached`,
  `cached_bytes`, `fallbacks`, `mismatches`, `inv_ms`, `inv_max_us`, `maps`, `mapped_bytes`
  ("Cached ring read" below); `layout`, where the NAL units came from and what the checks
  found ("NAL units without a scan" below); `seq`, the
  gaps in `MI_VENC_GetStream`'s frame number (`gaps`, `missing`, `resets`), or `"unknown"`
  if the number never moves; `pts`, the steps in the presentation times as the feed got
  them; `capture_ms`, recorderd's clock minus the presentation time (a histogram from 5 ms
  to 500 ms). The capture latency holds the sensor-to-encoder delay too, so only its change
  against an earlier run says how late a feed picked its frames up. Reads that are not a
  feed's (stills, `hw-test`, `ab-test`) are not counted: the counting is in the feed loop,
  not in the source.
- **Live view** (detail, `pipeline.live.front` and `.rear`; counted by the feed of the
  camera's live stream, atomics only; a camera without such a feed is left out). `stream`
  (`front_low`, `rear_main`, `rear_low`); `access_units` the feed converted and `published`,
  those that went to the cache and the viewers (the difference came before the first key
  frame with parameter sets, or waits in the feed); `deferred`, publishes that found the
  camera's lock held and went with the next access unit, and `waited`, the times the feed
  waited for the lock with 8 of them waiting (expected 0); `viewers`; `slow_viewers`,
  viewers dropped with a full queue; `work_ms` and `max_work_us`, what converting and
  publishing took the feed thread in total and at most. `work_ms` over the uptime is the
  ms/s live view costs that feed thread.
- **Threads** (detail, `sampler.rs`, `pipeline.threads`; sampled every 10 s on the `tick`
  thread, asked for or not). Per
  thread name: `ms_per_s`, the same at 1.0 GHz (`at_1ghz`: times the window's mean clock,
  `mean_khz`, from cpufreq's `time_in_state` or else `scaling_cur_freq` read once a second),
  the window's minor and major page faults, and totals since the thread started (`total_ms`;
  `total_stat_ms` from fields 14 and 15 of `/proc/<pid>/task/<tid>/stat`, the figure a shell
  reads). `source` says what the CPU times are: `cpuclock`, each thread's own CPU clock
  (`clock_gettime` on the id `pthread_getcpuclockid` gives), the scheduler's count in
  nanoseconds, which the camera's kernel keeps though `schedstat` is compiled out of it; if
  the kernel refuses those, `schedstat`, else `ticks`, 10 ms at a time to whoever runs at the
  tick, and the log says so once (`mixed`: a thread ended during the sample). Only a thread of
  the same process can read these clocks, so the exact figures of recorderd's threads are
  here and nowhere else. The sampler's own cost is the `tick` row, and `sample_ms` is the last
  sample's wall time (budget 0.5 ms/s; estimated 0.2 ms/s from a clock and a small `/proc`
  read per thread).
- **Preflight** (`preflight.rs`; detail `pipeline.preflight`). Once at the start, on its
  own thread, what the system is really set to:
  `recorderd: preflight: card /dev/mmcblk0p1 on /mnt/mmc vfat (rw,noatime,…), cluster 32768 B, statvfs at start 3512.4 ms; scheduler mmcblk0 "noop [deadline] cfq"; cpufreq ondemand 400000-1200000 kHz (hardware 400000-1200000, now 1008000); vm dirty_ratio 20 dirty_background_ratio 10 …; schedstat yes; 1000 clock reads 143 us`
  After the bring-up a second line gives the scheduling class and priority of the kernel
  threads, and the SHA-256 drivers in `/proc/crypto`:
  `recorderd: kthreads: fifo 98: vif0_P0_MAIN, vpe0_P0_MAIN; other nice 0: kworker x2, mmcqd; sha256 in /proc/crypto: sha256-generic (100)`.
  (The values in both examples are made up: they show the format, not the camera.)
  When the card writer paces its write-back while the kernel's dirty limit is a ratio
  (`vm.dirty_bytes` 0), a line of its own says so, and `writeback_note` in the status has
  it (`null` otherwise): `recorderd: write-back paced with the kernel's dirty limit as a
  ratio (vm.dirty_ratio 20, vm.dirty_background_ratio 5, vm.dirty_bytes 0): …`. That is
  the pair `vm_dirty=ratio` asks for, and the one a launcher that sets no limits would
  give ("Write-back paced by the card writer").
  It reads `/proc/mounts`, `/proc/<pid>/stat`, `/proc/crypto`, `/proc/sys/vm` and `/sys`,
  and calls `statvfs` on the recording folder and times it (`statvfs at start`, status
  `card.statvfs_at_start_ms`). The first `statvfs` after a mount reads the whole FAT; this
  one need not be that first one, since the launcher (`dtt-recorderd`) runs `df /mnt/mmc`
  in the background before it starts recorderd, so the figure is what recorderd's start
  waited for the card's free space, whoever asked first. It opens nothing under
  `/proc/mi_modules` and no file on the card, so Format card is not affected.

### Live view from the feed threads

Live view (API.md §7) shows one stream of each camera: the front's low-resolution stream,
and the rear's low-resolution stream where the backend has one, else the rear main stream
(`live::live_stream`, API.md Q7). What a viewer gets on the socket is unchanged.

- **Who publishes.** The feed thread of that stream, right after it took the access unit
  from the encoder and before it offers it to the engine queue (`live::LiveFeed`, called in
  `runner::start_media_feeds`). It converts the access unit as the engine did (parameter
  sets from a key frame, an `hvc1` sample) and hands it to the hub. Before, the engine
  published after the queue: every engine step delayed the picture (a fragment's assembly
  each second, a command, an activity-log sync), and an engine that fell behind made the
  queue drop the front's live stream first (CAMERA-ISSUES R20: the live picture lagged
  "exactly like the clip"). Now a viewer's delay is the feed's wake-up, and a GOP the queue
  drops is still shown.
- **The hub is made before the engine** (`main.rs`; `engine::Config::live`), because the
  feeds start right after the bring-up. The engine only ends the streams at its stop
  (`unavailable`) and reports the hub's counters.
- **Locks.** Each camera has its own state and lock, so the two cameras' feeds never meet.
  A feed does not wait for its camera's lock either: where a viewer joining holds it, the
  converted access unit waits in the feed and goes first with the next one, in order
  (`pipeline.live.<camera>.deferred`); only with 8 waiting does the feed wait with the
  next one (`waited`). A joining viewer holds the lock to copy at most 300 references and puts
  nothing into a channel under it; a status reads counters only. The reason: `std`'s mutex
  has no priority inheritance, and the rear's live stream is its recorded main stream, so
  its feed must not be held by a viewer's thread.
- **A new viewer starts from the cached GOP**, as before: the parameter sets and the access
  units since the last key frame, at once.
- **Not changed.** The frame rate a viewer is told is the stream's configured one (the
  engine never passed another). A rear camera that is not on the cable is published as
  before (the decoder's picture; camweb refuses rear live view by the status). The engine
  still reads the parameter sets of every key frame for the clips: that double work on the
  live streams goes with a later stage, and until then the conversion's CPU is moved, not
  saved.
- **What it costs the feed.** Measured on the development Mac (release build, a hot loop,
  one viewer): converting and publishing one access unit takes about 1.2 µs at 750 B, 3.8 µs
  at 4 kB and 37 µs at 60 kB. At 15 to 20 times that, the rear main stream (12 Mbit/s at
  25 fps, about 60 kB each) would cost `venc-rear-main` 14 to 18 ms/s on the camera and the
  front low stream costs `venc-front-low` about 2 ms/s. That is an estimate;
  `pipeline.live.<camera>.work_ms` over the uptime is the measurement.
- **The simulation** has no feed threads: its merged runner publishes with the same
  `LiveFeed`, right before the engine gets the access unit.
- **Measuring it.** `recorderd live-probe --camera front|rear --seconds N` reads one stream
  the way camweb does and reports, besides the gaps over `--gap-ms`: `frame_ms` (the
  stream's frame period, its most common media-time step), `arrival_gap_ms` (`p50`, `p99`,
  `p999`, `max` of the intervals between two frames' arrivals, counted in 0.1 ms steps) and
  `gaps_over_2_frames` / `gaps_over_3_frames`. It reads recorderd's socket on the camera, so
  it says what the hub delivers, not what the Wi-Fi link then does. On the development Mac
  (`tests/live_from_feed.rs`, debug build) an access unit reaches a viewer under 1 ms after
  the source handed it out, with the engine stalled 250 ms of every 300 ms. Nothing here
  has been run on the camera yet (docs/RECORDERD-VALIDATION.md V23).

### Feed errors and channel restarts

A feed thread ends only when its source ends (a stop; the simulation) or the queue is gone.
Until S03 any error of a source ended its thread without a word: one failed
`MI_VENC_GetStream` and the stream delivered nothing more in that boot, while the engine
restarted its channel every 5 s for nothing, since no thread was left to read it. For the
rear that broke D18 until the reboot. Whether the MI calls ever fail on this camera is not
known; a read that races a restart is one way.

- **The feed loop** (`runner.rs`). An error of the source is counted
  (`pipeline.feed_errors.<feed>`; with the detail `feeds.<stream>.errors` and the newest
  text in `feed_last_errors`), and the source is called again after 50 ms: at most 20 calls
  a second on an error that stays, so a feed thread never spins (at a raised priority it
  would starve the engine and the card writer). The feed tells the engine at most once a
  second, with a message that never waits for room in the queue; the engine puts the count
  and the text into its pipeline line (above). A feed thread prints nothing. The same loop
  serves the microphone (`audio`) and the sensor feeds (`gps`, `motion`, `pmu`).
  `feed_errors` is the errors the source returned plus the failed `MI_VENC_ReleaseStream`
  calls.
- **The VENC reader** (`hal/sigmastar/venc.rs`). No read without a frame comes back at
  once for ever:

  | What the read found | Descriptor | The feed gets | The wait |
  |---|---|---|---|
  | no descriptor (`MI_VENC_GetFd` failed: the channel is not there) | none | nothing yet | 20 ms in the first second after a loss, then 500 ms |
  | `poll` timed out | kept | nothing yet | 500 ms, in `poll` |
  | `poll` reported an error or a hang-up, or `MI_VENC_Query` failed (the channel was destroyed: a restart) | closed, asked for again | nothing yet | as without a descriptor |
  | readable, but no packs | kept | nothing yet | none twice in a row, then 5 ms each time |
  | `MI_VENC_GetStream` failed | closed, asked for again | an error | the feed loop's 50 ms |
  | `MI_VENC_ReleaseStream` failed | closed, asked for again | the access unit (it was copied before the release) | none: an access unit was delivered |
  | the access unit before came again | as its own release left it | nothing yet; from the third in a row an error | 20 ms; from the third the feed loop's 50 ms |

  After a failed release the encoder may hand the same access unit out again. Written
  twice, a P-frame would be decoded against itself, so the feed leaves out an access unit
  with the time and the size of the one before and counts it (`duplicates`). A ring that
  keeps the access unit (every release fails) hands it out on every read, without a wait
  of its own: the first two repeats in a row are waited for here, 20 ms each, and every
  further one is an error for the feed loop (`VENC channel N: the access unit before came
  again, 3 times in a row (MI_VENC_ReleaseStream failed: 0x…)`), which counts it, tells the
  engine and waits its 50 ms. Such a ring is read 20 times a second. Until 21 Dec 2026 the
  read looped on the repeats without a wait and never came back to the feed loop, which
  then neither counted an error nor told the engine nor saw a closed queue: about 311,000
  reads in 500 ms against the tests' stand-in MI functions on the development Mac (debug
  build), a thread that never slept. No frame comes meanwhile, so while recording the
  liveness check takes the stream for faulted after 2 s and restarts its channel, every 5 s
  until frames come. A restart destroys the channel and its ring and creates them again;
  whether a release fails that way on the camera at all, and whether a restart then ends
  it, is not known. The readers that are not a feed (stills, `hw-test`, `ab-test`) keep
  both failures as errors: a still ends its 1.5 s wait at once, a bench capture stops.
- **What a restart is.** `EncoderControl::restart` (the liveness check after 2 s without
  frames, D18 below) is the one thing that tears a chain down while the recorder runs. On
  the camera it takes that camera's burn-in regions off and destroys them (`MI_RGN`),
  stops and starts the camera's whole chain (sensor or decoder input, VIF, VPE or DIVP,
  every VENC channel of that camera; the bring-up was measured at 540 to 670 ms), reloads
  the picture settings for the front, and puts the regions back. The other camera is not
  touched. So "no region is created or destroyed while recording" and "the rear chain is
  never torn down" hold for normal running only: a restart does both for its camera, and
  D18 forbids switching the rear off as a policy, not this repair. No frame of that camera
  is encoded meanwhile, and the ledger shows the hole as frames the encoder left out. After
  a fault (the liveness check's 2 s) the stream rejoins at the next clip set; a restart
  that is over before that (a forced one, below) is expected to leave a gap in the clip
  being written, which has not been looked at on the camera.
- **After a restart** the reader finds its descriptor dead, gives it up and asks for the
  new channel's every 20 ms for a second (the 4K ring is estimated to hold 0.4 to 0.7 s
  of the stream, so the 500 ms it waited before could cost frames of the new channel).
  That second starts again with every descriptor that was held and then lost, also when
  no frame came since the loss before: until 21 Dec 2026 the time of the first loss was
  kept until a frame came, so the second restart of a camera that gave no picture in
  between was looked for every 500 ms. A descriptor that fails within 20 ms of being
  handed out starts no new second (nor does a failed `MI_VENC_GetFd`): a channel that
  stays broken is asked twice a second once its second is over.

None of this has run on the camera yet. `--lab-restart-front` and `--lab-restart-rear`
(below) are how it is checked there.

### Cached ring read

Every encoded frame is copied once, out of the encoder's ring into recorderd's memory
(`hal/sigmastar/venc.rs`). In the ACCEPT run of 21 Dec 2026 (image 8b3a38a) that copy ran
at 30 MB/s: 6.33 GB of the 4K stream in 209 s of copying over 1800 s, 11.6 % of a core
(CAMERA-ISSUES R23). The search for the key NAL unit in the same bytes, once they were in
ordinary memory, took 0.013 %. The memory is slow because of how it is mapped:
`MI_VENC_GetStream` maps the channel's ring with the cache off, and every pack's address
points into that mapping.

A feed reads the middle of every large pack through a second mapping of the same memory, with the cache on
(`hal/sigmastar/ringmap.rs`; its module text has the reasoning in full). A stale cache
line would put wrong bytes into a clip without any error, so the rules are narrow:

- Only cache lines that lie wholly inside the pack are read through the cached mapping.
  The bytes before the first such line (up to 63), the last sixteen whole lines (1024
  bytes) and what follows them are read as before: at most 1,150 bytes a pack, about 1 %
  of a 4K frame of that run's mean size (117 kB).
- Before the read `MI_SYS_FlushInvCache` on the pack's whole lines (clean and invalidate
  by address), and after it, before `MI_VENC_ReleaseStream`, the same call again.
- Nothing is written through the cached mapping.
- A pack whose cached part would be under 4 KiB (packs up to about 5 KiB) is read as
  before, and is no fallback: the two system calls would cost about what they save.
- If the mapping or the first invalidate fails, that pack is read as before and counted
  (`fallbacks`). So is a pack whose two addresses do not agree (`phys` 0, or `phys` and
  the address it is handed out at differing within the page: both mappings begin on a
  page boundary), for which nothing is mapped at all. After eight such packs in a row, or
  an invalidate after the read that fails twice, the source reads the direct way for the
  rest of its life (`"cached": false`).
- Of every pack read this way the first and the last cached line are read the direct way
  as well and compared. If they differ, the pack is taken from the direct mapping, the
  difference is counted and logged (`mismatches`,
  `CACHED READ MISMATCH: pack at …`), and the source reads the direct way for the rest of
  its life. Two lines say nothing about the lines between them; they are there for the two
  ways the whole could be wrong, a mapping that is not the pack's memory and an invalidate
  that drops nothing.
- The mapping is kept from frame to frame. It grows over the packs seen until it covers
  the ring (about thirty `MI_SYS_Mmap` calls for the 4K ring, then none) and is unmapped
  whenever the source gives its descriptor up (a channel restart, an MI error: "Feed
  errors and channel restarts") and at the end. A frame that wraps comes as two packs,
  each read by these rules.

Why this is enough, in short. The encoder writes the ring behind the processor's back, and
a pack's bytes are final when `MI_VENC_GetStream` hands it out; its space goes back to the
encoder only at the release. The Cortex-A7's data caches are tagged by physical address,
so the first invalidate drops every line of the pack from every cache, whatever mapping
loaded it, and the read after it loads the final bytes from memory. That alone makes our
read right. The second invalidate and the margins are for everybody else: the kernel has a
cached mapping of each ring too, and a line we left in the cache could be found there,
stale, by kernel code that stores into part of it after the encoder has written under it.
So no line stays cached through us past the release, and no line is loaded that is not
wholly ours: the copy's prefetching (the camera's `memcpy` asks for lines up to 292 bytes
ahead, the core's own prefetcher has three line fills under way at most) stays inside the
1024 bytes left at the end.

Where the facts come from. No SDK header is in the tree. The three functions' arguments
(`MI_SYS_Mmap(phys: u64, size: u32, va: *mut *mut void, cache: u8)`,
`MI_SYS_Munmap(va, size: u32)`, `MI_SYS_FlushInvCache(va, size: u32)`), what the kernel
does for each, and how `MI_VENC_GetStream` maps the ring and fills a pack were read from
the camera's own libraries and modules of firmware 2.2.31ww, read-only, by disassembly.
The same three calls are not new to a recorder boot: the vendor's region library maps
every canvas this way and flushes it (`MI_RGN_GetCanvasInfo`, `MI_RGN_UpdateCanvas`), so
the burn-in has run them since it draws through the canvas. New is the memory they are
used on and that the mapping is read.

**On the camera** (bench, 22 Dec 2026, image 481acdd, a still scene, no rear camera;
RECORDERD-VALIDATION V26). `verify` for 12 min: 2.43 GB of the 4K stream compared byte for
byte, no difference, no fallback, 99 % of the bytes through the cached mapping. The copy runs
at 494 MB/s against 31, and the whole camera uses 34.7 % of its two cores against 38.8 %.
Twenty restarts of the front chain, twenty of the rear chain and forty times the panel's
`sleep` and back: no mismatch, no fallback, `inv_max_us` at most 7,210, and no frame missing
from the camera that was not restarted.

**Switch**, in `/data/recorder`, honoured in every image and read at recorderd's start:

| Line | Effect |
|---|---|
| none, or `venc_read=cached` | the cached read; `recorderd run --venc-read cached`, and what `run` does without the option |
| `venc_read=direct` | every pack from the mapping `MI_VENC_GetStream` hands out, as before this stage; no `MI_SYS` call is made. `recorderd run --venc-read direct` |
| `venc_read=verify` | the cached read, and every byte of it read again the direct way and compared; the direct bytes are the ones recorded. It costs both copies: for a check, not for a drive |

The cached read is the default since 22 Dec 2026. A stale line would be wrong bytes in a clip
with no error and no counter, since the two compared lines of a pack say nothing about the
lines between them: after a change to this code or to the kernel's modules run `verify` again.
The default is one line, `hal::RingRead::for_run`.

The launcher passes the key on as `--venc-read` and says so
(`recorderd: venc_read=direct: how the encoded frames are copied out of the encoders`); a
value that is not one of the three is said and recorderd's own choice stays. recorderd
logs what it runs with (`recorderd: ring read cached: packs are copied through a cached
mapping, their cache lines dropped before and after`), and each stream's source once at
its first cached read (`recorderd: VENC channel 0: packs are read through a cached
mapping`). `--venc-read` with any other value ends recorderd before the cameras come up.
The stills and the bench tools (`hw-test`, `ab-test`) read the direct way.

**Status**, `pipeline.feeds.<stream>.read` (detail): `mode` is what was asked for
(`cached`, `direct`, `verify`) and `cached` whether the cached mapping is what is read now
(false when the library has not the three functions, and after the source gave up). Both,
and `ring.capacity_bytes`, are there from the moment the feed starts: a stream that has
delivered nothing yet, or never does (the rear source while the rear camera has no
channel), shows them too. (Until 21 Dec 2026 the feed published them with its first access
unit or error, and such a stream read `direct` and `false` in a boot that read cached.)
`cached_bytes` of `copied_bytes` came through it; `fallbacks`; `inv_ms`, the time in
`MI_SYS_FlushInvCache`, which is not part of `copy_ms`, and `inv_max_us`, the longest such
call (a long one waited for `MI_SYS`'s lock: below); `maps`, the mappings made, and
`mapped_bytes`, what is mapped now (the ring's size
in whole pages once it is known: 4,149,248 for the 4K ring); `mismatches`, the packs whose
cached bytes were not the direct ones where the two were compared (two lines a pack; with
`verify` every byte, and its time as `verify_ms`). Anything but 0 there is a fault of the
cached read; the first five are described in the log. The cost of reading a stream is
`copy_ms` + `inv_ms`, and the `venc-*` rows of `pipeline.threads`.

**The `MI_SYS` lock.** The two invalidates are calls into `MI_SYS`, made while the pack is
held; the direct read makes no `MI_SYS` call. `mi_sys.ko` serves every call under one
mutex: each `MI_SYS_IOCTL_*` handler takes the same lock and keeps it until the call is
done (read from the module of 2.2.31ww, as is what follows). In most of what else takes it
in a recorder boot no further wait was found: the burn-in for every stamp, the
microphone's reads, a bind. An unbind is different: `MI_SYS_UnBindChnPort` waits under the
lock until the tasks of the port it unbinds are finished, asleep 10 ms at a time, and
nothing in the code ends that wait. recorderd unbinds when it restarts a camera's chain
(every bind of that camera, and its preview), when the panel goes to `sleep` and when it
comes back (one unbind and one bind each), when the layout changes between two that have
different rates (`display_fps`, `display_off_fps`), when a preview is built again after a display
stall, and when a stream's frame rate changes. So while the rear chain is restarted a
front feed can sit in `MI_SYS_FlushInvCache` with a pack in hand for as long as an unbind
takes, up to twice a pack, while the encoder goes on filling its ring (an estimated 0.4 to
0.7 s of the 4K stream). A wait longer than that would make the encoder leave frames out,
which shows as that stream's `pts.missing` and not as a drop of the recorder. On the
camera the longest invalidate through twenty restarts of either chain and forty switches of
the panel was 7.2 ms (V26 D, 22 Dec 2026), and no frame was missing that the direct read
kept. Nothing in the code limits the wait: a chain that is truly stuck was not tried.

### NAL units without a scan

An MP4 sample has each NAL unit behind its length where the encoder's bytes have a start
code, so recorderd must know where every NAL unit begins. Until S21 it searched all bytes
for start codes, on the engine thread and for live view again on the feed thread, and copied
the access unit into a second buffer. Now the feed thread finds the NAL units once, without
reading the slice, writes the lengths over the start codes in the buffer the ring was copied
into, and the clip, the hasher and live view share that buffer (`nalus.rs`; its module text
has the reasoning).

- **The layout.** The parameter sets in front of the slice are walked with the ordinary
  search (about 100 bytes, key frames only). Behind the first slice's header a NAL unit can
  only begin at a pack's first bytes or where a pack's `info` names one, and each such place
  is looked at, a start code that lies across two packs too. It is used only if everything
  in it holds on that access unit: `00 00 00 01` in front of every NAL unit, valid headers,
  no stray zero before a start code, slices last, packs that add up to the bytes.
- **The fallback.** Otherwise the access unit is scanned as before and counted
  (`fallbacks`; the first five are described in the log).
- **The check.** A second slice inside a pack that nothing mentions cannot be seen that way.
  recorderd never asks the encoder for more than one slice a frame (`MI_VENC` has a call for
  it, which is not made). As a guard the first 64 access units after every (re)open of a
  channel are scanned as well, then one key frame in 256 and one other frame in 256. One
  difference (`mismatches`, `NAL layout: MISMATCH` in the log) and that stream is scanned for
  the rest of the boot (`"scanning": true`). An encoder that began to split its slices in the
  middle of a run would have up to 255 frames written with two slices under one length before
  the check sees it.
- **The samples** are byte for byte those of before for `hvc1` and `hev1`: `hvc1` begins
  behind the parameter sets in the same buffer. Start codes of three bytes or stray zeros
  need a new buffer (`rebuilt`); parameter sets behind a slice are cut out by a copy.
- **The key flag** comes from the same layout (a VPS, or the first slice's type).
- **Budgets.** The queues count whole buffers, the parameter sets an `hvc1` sample leaves
  out among them, once each: a clip's buffer that live view still shows is the card writer's
  or the hasher's to count, and live view holds at most one GOP of them, where it had copies
  of its own before.
- **Not converted**: what `VencSource::read` gives the stills, `hw-test` and `ab-test`. A
  JPEG or an `.h265` file stays as the encoder wrote it.

What the encoder says of its packs was read from the camera's library (`libmi_venc.so`,
the same file in all firmware here, by disassembly; no run on the camera yet):
`MI_VENC_GetStream` sets `offset` and `nal_count` of every pack to 0 and then fills `info`,
`nal_count` and `nal_type` of the first pack only, by searching the first 1500 bytes of it
for start codes until the first slice. So `info` never tells more than the walk does, and it
says nothing of further slices. It is checked all the same. `nal_type`, and the length of the
last NAL unit named, are written only when that search meets the slice: in a frame that wraps
round the ring inside its parameter sets they are an earlier frame's. `verify` does not
compare them there, and does not expect a NAL unit to be named whose type lies in the next
pack.

**Switch**, in `/data/recorder`, read at recorderd's start and passed on as `--venc-layout`:

| Line | Effect |
|---|---|
| none, or `venc_layout=trust` | as above |
| `venc_layout=scan` | every byte is searched, still once and without the second copy |
| `venc_layout=verify` | lab images only: every byte is searched and compared with what the packs say. The clips are made from the search. `recorderd hw-test --venc-layout` compares the same way without recording (and writes no `.h265` files) |

**Status**, `pipeline.feeds.<stream>.layout` (detail): `mode`; `trusted`, access units that
were not scanned; `checked`, those whose layout was compared with a scan; `fallbacks`;
`mismatches`; `scanning`; `scanned`, all access units read in full, whatever the reason;
`rebuilt`. With `verify` also `verify`: `units` compared, `wrong` (the layout from the packs
held and was not the scan's) and `unproven` (it did not hold); `packs`, `max_packs`, `nals`,
`max_nals`, `nal_types`, `short_codes` (start codes of three bytes), `continued` (packs that
do not begin with a NAL unit: a frame that wraps), `offsets` (packs whose `offset` is not 0),
`no_info` (packs that say nothing), and what the scan did not confirm: `count_bad`,
`info_bad`, `type_bad`. The first three access units of each stream are described in the log.
Whether `seq` advances is in the feed's `seq`. The check on the camera is RECORDERD-VALIDATION
V27.

### Incident hashing: the hasher and the journal

Until S04 the engine thread hashed every fragment of a protected clip as it wrote it (the
fragment's SHA-256 and the whole file's running SHA-256), and the card writer opened,
appended, synced and closed the journal for every line. With the repo's figure for SHA-256
on this CPU (docs/research/toolchain.md, 35.5 instructions per byte) that is an estimated
430 to 640 ms of engine time per second at the bit-rate caps; it was never measured on the
camera. Now the engine does no SHA-256.

- **Bytes.** `ClipWriter::flush` hands the fragment's buffers (since S14 the head and the
  sample buffers as collected, not one joined buffer) to the write and, shared, to a hasher
  job queued right behind it. The hasher walks them in the order the write gave them to the
  kernel. The card writer passes the job on once the
  fragment is written (as before) and decides then whether the bytes go along: the hasher
  holds at most 8 MiB of fragments it has not hashed yet (`incident::HELD_BYTES`; at the
  default caps a front fragment is about 5.6 MB). A fragment that does not fit goes without
  its bytes and is read back from the card. No fragment is left out, and neither the engine
  nor the card writer waits for the hasher.
- **A fragment larger than the 8 MiB.** `front_bitrate_mbps` goes to 80, and from about
  68 Mbit/s a front second at its cap is over 8 MiB (8.5 to 10 MB). Such a fragment goes
  along when the hasher holds nothing, and is then all it holds: the most held is 8 MiB,
  or that one fragment. Until 21 Dec 2026 it never went along, whatever the hasher held,
  so at those caps every front fragment of a protected clip was read back (8.5 to 10 MB a
  second beside the recording, and from the card itself: a synced fragment's pages are
  dropped from the page cache), `live_share` counted none of them and the whole-file hash
  never came from memory. What comes while such a fragment is held is read back: at those
  caps that is the rear's fragment whenever its second ends while the front's is being
  hashed. Not measured on the camera, at any cap.
- **Fragment hashes** come from memory whenever the bytes came along (`"hashed": "live"`),
  whatever happened to the fragments before it. Fragments written before the impact, and
  the ones that did not fit, are read back (`"hashed": "catch_up"`).
- **The whole-file hash** is a running state per file. It takes a fragment from memory
  while it is level with the newest one (a clip protected from its first byte, or one whose
  read-back has caught up). Otherwise it is brought up from the card in 1 MiB turns
  (`incident::SLICE_BYTES`) when no job waits, so a fragment that missed memory does not
  send the rest of its clip to the card, and at the close only what the whole-file hash
  still lacks is read. The hasher opens the clip for one turn at a time and keeps nothing
  open in between.
- **The journal** (`.manifest.partial`) is the card writer's. The hasher sends it each
  line; the writer appends a line only when the bytes it names are synced, so a power cut
  never leaves a journal that names bytes the card may not have. All lines of a journal
  that are due go in one append with one `fdatasync`, right after the clip's own sync (and
  at a barrier). No journal stays open between appends, and an append never creates the
  file: a journal that was removed (its manifest is signed, Not an event, a delete, a
  format) is not made again by a late line. While a clip is open, lines of a file that is
  already closed wait for the next sync of any clip or the next barrier, so the card
  flushes once for all of them. While no clip is open (after a stop) no such sync is
  coming: a line goes to the card when it arrives.
- **A whole-camera stop** (a power-loss warning, powerd's shutdown) closes every clip and
  writes the clean-stop mark as before, then gives the hasher at most 300 ms
  (`incident::STOP_WAIT`) to finish the fragments it was handed with their bytes, and the
  card writer writes their lines (engine step `hasher_wait`). Reading back and the
  manifests are not waited for; what the hasher sends later goes to the card when it
  comes. Until 21 Dec 2026 the stop did not wait at all and a closed file's lines only
  went with the next sync of a clip, which after a stop never came: the hashes of the
  fragments written last stayed in memory, and after an impact followed by a power loss
  the next start hashed those fragments from the card as it found them. Not measured on
  the camera: how long the hasher needs for the last fragments at the caps.
- **Cancel** (Not an event, a delete, a format). One lock is checked right before, and held during,
  every step that puts a manifest in place (hasher: the rename of the signature, the
  rename of the manifest, the removal of the journal, each by itself), every journal
  create and every journal append (card writer). After `cancel_file` returns, no
  job started before it makes a journal or writes a journal line or a manifest for that
  file; a clip protected again afterwards gets a new job that is not covered. The card
  writer has that lock through a journal's `fdatasync`, seconds on a busy card, so the
  engine cancels only for a format, when nothing is recorded; Not an event and a delete
  cancel in their task on the card writer, which waits for a rename of the hasher at most.
- **The card writer never waits for the hasher.** The hasher signs and writes its two
  temp files, with their `fsync`, before it takes that lock, and syncs the directory
  after it has let it go: it has the lock for a rename. (Until 21 Dec 2026 it had it for
  the whole manifest write, and the card writer waited for it, between two writes of
  media, whenever a journal was to be made meanwhile.) But for a cancel, the card writer only takes
  the lock when it is free. A journal that is to be made while it is taken is owed: its lines
  are kept, and the next journal op or sync of a clip makes the file and appends them; a
  job cancelled by then makes none, nor one whose manifest is in place by then (the hasher
  notes the job under the lock that places it: a journal made behind its manifest would
  have the next start sign the clip again). Lines that are due while it is taken stay for
  that same next time. Only a barrier, whose caller waits for all of it, tries again for up to
  20 ms (`writer::BARRIER_JOURNAL_WAIT`). A job cancelled between two of the hasher's
  steps leaves no temp file; what it had put in place is removed by the one who cancelled.
- **Barrier and Format card.** A full barrier is writer, hasher, writer
  (`Engine::hasher_barrier`): the jobs reach the hasher, the hasher finishes, its journal
  lines and removals reach the card. `format_sd` cancels the hashing of the clips it is about
  to erase, then waits for one before the unmount, so nothing of the card is open then and
  nothing is written after it. The clean stop of a simulation or a test waits for one too; on
  the camera (`background_recovery`) the stop waits for the hasher for at most 300 ms, as a
  whole-camera stop does, and the next start signs what was left from its journal: reading a
  clip back can take longer than the supervisor waits before it kills the recorder.
- **Status** (`pipeline.hasher`, in every status): `fragments.live` (hashed from memory),
  `fragments.read_back` (written while protected but hashed from the card: they did not
  fit), `fragments.catch_up` (written before the protect), `live_share` = live / (live +
  read_back), null until one of them exists; `held_bytes`, `max_held_bytes`,
  `budget_bytes` (`max_held_bytes` is over it only by one fragment that is larger than
  the budget by itself); `ram_bytes` and `card_bytes`, the bytes hashed from each;
  `whole_ram_bytes`, the part of the whole-file hashes that came from memory; `files`,
  `signed`, `failed`; `journal.lines`, `journal.syncs` (appends, one `fdatasync` each) and
  `journal.dropped` (lines not written: cancelled, or the journal was gone). The log has a
  line per manifest:
  `recorderd: manifest Event/Front/EV…F.mp4: 61 fragments (48 from memory, 0 read back, 13 catch-up), 6.4 MB, whole-file hash 0 % from memory, signed 0.3 s after the close`
  (made-up figures: they show the format).

Not measured on the camera: whether the hasher, at nice 10, keeps up at the caps. A front
fragment at the default 45 Mbit/s is most of the 8 MiB, so a hasher that needs longer than
a fragment's second for one has the next read back; `live_share` and `max_held_bytes` show
it (RECORDERD-VALIDATION V22, whose `live_share` criterion is for the default caps). The
hashing work is the same as before; only its thread changed.

### Fragments: one `writev`, no copy at the cut

Until S14 every recorded byte was copied twice more when its fragment was cut, on the engine
thread: `ClipWriter::flush` joined each track's samples into one buffer, and
`mp4::write::fragment` joined those behind the `moof` into another (and built the `moof`
twice, the first time for its length). At 4K that is two new buffers of about 5.6 MB a second
for the front main stream alone, both above the size glibc always maps on 32-bit (512 KiB),
so each was mapped, page-faulted and unmapped. Now no sample is copied there.

- **The cut.** `flush` builds the head only: the `moof` and the `mdat` header, 532 bytes for
  a 4K second with audio, in one pass (the box sizes and the `trun` data offsets are filled
  in once the `moof` is complete). The buffers the samples were collected in, one per video
  sample and one per audio frame, move into the write behind the head as they are
  (`mp4::write::Parts`, built by `fragment_parts`).
- **The write.** The card writer gives the buffers to the kernel with `writev`, at most 64 a
  call (`writer::WRITEV_BUFFERS`; the list stays on the stack). A 4K fragment at 30 fps with
  audio is 47 buffers and one call; 1080p60 with audio is 77 and two calls. (Since S15 a call
  also ends where a slice of the paced write-back does: "Write-back paced by the card
  writer".) A call the kernel
  cuts short is followed by one for the rest of its buffers, from the byte it stopped at,
  before the next buffers are taken; an interrupted call is made again; a call that takes
  nothing is the write's error, as before. The write-back start, the `fdatasync` policy, the
  journal lines and the order of the card's steps are unchanged, and so is every byte of
  the file.
- **The hash.** The hasher job of a protected clip shares the same buffers and walks them
  through the same iterator the write uses (`Parts::iter`: the head, then every sample), so
  a digest from memory is the digest of the bytes in the file. Its 8 MiB budget counts the
  buffers' bytes.
- **Since S21** no access unit is copied on the engine thread at all: a sample is a part of
  the buffer the encoder read made ("NAL units without a scan"). A viewer's live fragments
  are one access unit copied once behind its head. There is no buffer pool: the buffers come
  from malloc and are freed by the thread that used them last (the card writer, the hasher,
  or live view when its GOP ends).
- **Status** (detail). `pipeline.writer.writev`: `fragments` written, the `writev` `calls`
  and `buffers` they took, `max_buffers` (most in one fragment) and `short` (calls the
  kernel cut short; the rest went with the next call). `pipeline.engine.steps`: one row per
  named step of the engine since the start (`fragment`, `cut`, `open_writer`,
  `close_writer`, `new_set`, `loop`, `protect`, `status`, `barrier`, `activity_log`, and
  `hasher_wait`, a whole-camera stop's wait for the hasher) with
  `n`, `mean_ms`, `max_ms` and the runs of 5 ms and of 20 ms or more (`over_5_ms`,
  `over_20_ms`; 20 ms is the plan's budget for an engine step). `pipeline.engine.slowest`
  names only the step of the one slowest input, so it cannot say how long a cut took once
  something else is slower. `fragment` is one access unit into its clip and, when one is
  due, the cut. `cut` is the cut alone: the head, and the
  fragment handed to the card writer (with the card work in line, as in a simulation, the
  write too). The times are wall time on the engine thread.

Measured on the development Mac (release build; the ignored test of
`tests/fragment_writev.rs` prints it): the cut of a 5.6 MB fragment in 47 buffers took 0.37
to 0.94 ms the old way (median of 40 cuts, four runs; the worst single cut 4.2 ms) and takes
1.2 to 1.7 µs now (worst 7.8 µs). Nothing of this has run on the camera. The plan's
estimates for it: 30 to 45 ms per cut before and under 2 ms after, 24 to 40 ms/s of copying
and 9 to 20 MB of short-lived memory less. `pipeline.engine.steps.cut` and the process's
`VmHWM` are how it is checked there (RECORDERD-VALIDATION V24). Until S21 the conversion of the key frame that makes a cut due
(a scan for start codes and a copy, an estimated 4 to 8 ms for 700 kB) was in the same
`fragment` step.

The page faults this saves are an estimate as well, and no pass criterion. The two buffers
that are gone were always mapped. What remains comes from malloc, and whether glibc takes a
150 kB sample from its heap or maps it depends on its mmap threshold, which moves at run
time: 128 KiB at the start, raised to the size of each mapped buffer that is freed, up to
512 KiB on 32-bit. A key frame above 512 KiB is mapped and faulted in every time whatever
the threshold, on its feed thread, about 170 faults for 700 kB (until S21 once more as the
sample on the engine thread). recorderd does not pin the thresholds:
`mallopt(M_MMAP_THRESHOLD)` cannot go past 512 KiB there and also stops the trim threshold
from adapting, and what that does to the resident memory of a camera with about 30 MB
available has not been measured. The thread table's minor faults are written down for each
run instead (V24). glibc reads `MALLOC_MMAP_THRESHOLD_` and `MALLOC_TRIM_THRESHOLD_` from
recorderd's environment, which gives a comparison without a build.

One more thing follows from the same rule and is not measured either. A joined fragment was
a mapped buffer, so what a card stall held in the writer's queue went back to the kernel as
it was written. Sample buffers under the threshold go back to malloc's heap, which gives
pages back only from its top: after a stall `VmRSS` can stay higher than before it, by at
most what the queue held (its budget is 12 MB), although that memory is free for the next
samples. V24 writes `VmRSS` down before a stall and after it.

### The card writer's queue: card work only

Everything the card writer does waits its turn behind what was queued before it, the
fragments included. Until S08 four things in that queue were not card work, or were more
card work than they had to be. In the 30 minute run of 21 Dec 2026 with a `dd` writing
beside the recorder (card 98 % full, 119 GB FAT32) the writer's slowest ops were a fragment
write of 29.4 s, a loop pass of 10.9 s and a sync of 6.5 s, its queue reached 36 MiB against
a budget of 32, and 13,073 frames were dropped from the files. What share of that each of
the four had was not measured; each is a wait every fragment behind it shared.

- **Thumbnails.** A clip's thumbnail was encoded by a task in the queue, under the lock the
  JPEG encoder shares with the phone's still requests, and the encoder waits up to 1.5 s for
  a picture. That was at every clip change, twice (front and rear). Now the `thumb` thread
  (nice 10) encodes; the engine takes the bytes at its next input and queues an ordinary
  write under the name the clip set has by then (`thumb.rs`, `Engine::poll_thumbs`). The
  helper does not write the file itself: a protect may have moved the set to `Event`
  meanwhile, or a delete removed it, and a write by the path the helper was given would
  race the writer's ordered renames and deletes. On the card writer the write is skipped
  if the clip is gone. A barrier (`Engine::writer_barrier`) takes the encoded thumbnails
  before it waits and only the writer's results after, so it leaves the card writer with
  nothing to do, which a format relies on. (Not an event did too while the engine moved
  the files itself: a thumbnail written under the `Event` name meanwhile stayed behind
  alone, listed as a protected clip set of one picture; `tests/slow_card.rs`.) A whole-camera stop writes no thumbnail, neither one still being
  encoded nor one already encoded (`thumbs.dropped` counts both); a clean stop waits up
  to 2 s for it.
- **Requests** (`Engine::run_requests`). Not an event, a delete and a mark of an older
  time read, move or delete files. The engine did that itself, after a barrier: on the
  camera Not an event for about 30 clips held it up to 6.4 s, and 500 to 2,600 frames were
  lost in every run. Now each is a list of tasks for the card writer: one that finds the
  clips on the card, then one for each clip set, given to the writer when the one before
  is done, so the recording's writes go between; and one request after the other. The
  answer goes out when the last is done. The socket's thread waits 30 s for it, and camweb
  35 s for Not an event and delete (5 s for everything else): it used to give up after 5
  s, while the clips were still being moved, and the owner tapped again. For a set in
  memory, which may be open, the engine's names change when the command comes and the task
  is queued at once, as for a protect: what is recorded after it, a new clip set or a mark
  that protects the set again comes behind it in the queue. The card is never searched for
  a set in memory that is not in `Event`: a second request for it is `not_found`, also
  when a mark protects the set again before its turn comes. A photo's JPEGs are encoded on
  the engine and written by the card writer. A stop finishes the requests that came before
  it, once the clips are closed; what is left at a format is answered with `sd_busy`, at a
  pulled card with `sd_missing`. The engine still waits for the card where nothing is
  recorded: at a stop, a format, a card put in, and at the 64 MB floor, where the loop
  pass decides whether a clip set may start. And the photo's encode can wait up to 1.5 s
  for a picture. Meant to end the loss above; not yet measured on the camera.
- **The loop pass.** `make_room` read the card's free space and then listed every clip set
  with its size: one `stat` per file on the card, each a linear search of its folder on
  FAT (on the order of a second cold for about 1,300 clips, by the scan's own note). It
  needs no sizes. A pass now reads the free space, and only
  when that is short lists names (`scan_names`), deletes the oldest set, and reads the free
  space again for what the deletion gave. Most passes are the one `statvfs`.
- **The engine does not read the card's space.** On FAT, `statvfs` waits for the lock a
  deletion holds, and the first one after a mount counts the whole FAT (1 to 2.6 s here).
  The engine read it at every clip set start, beside the loop pass it had just queued, and
  in every status reply. On the camera the first clip set start after a boot held the
  engine for 1.07 to 1.2 s (22 Dec, images 1d4755f and 600f405, 6 GB free, so not the wait
  at the floor; the later starts took under 20 ms). Now only the card writer reads it: each
  loop pass, and a read queued for the engine when the last reading is 10 s old or there
  is none. The engine uses the last reading less what the recording wrote since
  (`Engine::space_estimate`). Before the first, status gives the preflight's reading of the
  boot card (its own thread, at the start; not with a quota); after another card or an
  error it leaves `sd.free_bytes` and `total_bytes` out until the card writer has read
  them. A clip set that starts with nothing known starts: the pass queued ahead of its
  files stops the recording if the card is full of what it may not delete. At the floor a
  start still waits for the pass and judges its reading. Writes by others (a download's
  temporary file, the `dd` of ACCEPT) are in the estimate only from the next reading.
  Status `pipeline.loop.space_writer_reads`; `tests/loop_storage.rs` (every read of the
  simulated card's space is on `card-writer`).
- **`sd.protected_bytes`.** The protected clips were sized every 10 s (a listing of the
  card and a `stat` per protected file). Now after a change to them (a clip protected or
  released, a protected file closed, its manifest signed, a deletion, a photo, a format, a
  card put in, the start-up check's result) and otherwise once a minute, which is how far
  the figure can lag a protected clip that is being written.
- **One sync burst per clip set.** Each file used to count its own fragments and sync on
  its own count, so a set of three files committed to the card at three unrelated moments
  every 2 s (on FAT an `fdatasync` also writes out the allocation table's dirty blocks, so
  each was a commit of its own). Now the stream that leads
  the clip set (the front) counts, and its fragment that is due syncs the front's file, then
  the rear's, then the low-resolution file, and then the journal lines of all of them are
  appended (`clip::SyncRole`, `writer::SyncAfter::Burst`). The number of `fdatasync` calls
  is the same; they come together. While the front has no file open (a fault, a card
  error) each file counts for itself again. So it does once the front has given no frame
  for 250 ms (`engine::LEADER_SILENT_US`: a sensor that stopped is called a fault only
  after 2 s): the files it led are synced at once, without waiting for their next
  fragment (`writer.bursts.leader_silent` counts these; on a healthy camera it stays 0).
  A file that is led but sees no burst for two fragments past its count syncs itself
  (`clip::LED_GRACE`; `writer.bursts.alone` counts these): that is left for a front whose
  frames come and are dropped at the card writer's queue. A burst whose leader's write
  failed still syncs the others.

What a power cut without warning can cost has changed with the burst, and it is the price
of the stage. With 1 s fragments, as seconds of video not yet synced at the worst moment
(the card writer's queue and the sync's own time come on top, before and after):

| File | Before S08 | Since S08 |
|---|---|---|
| front, in the loop | 2 s | 2 s |
| rear and low-resolution, in the loop | 2 s | 2 to 3 s, by where its fragments end between the front's |
| front, protected | 1 s | 1 s |
| rear, protected | 1 s | 1 to 2 s |
| low-resolution, protected set | 1 s | 2 to 3 s: it keeps the loop's count and is in every second burst |
| rear in the loop, when the front falls silent | 2 s | 3.3 s at most: 2 to 3 s as above and the 250 ms until it is synced, then 2 s on its own count |
| rear protected, when the front falls silent | 1 s | 2.3 s at most: 1 to 2 s as above and the 250 ms, then 1 s on its own count |

The last two rows are the front camera failing at the moment of an impact, with the rear
still recording. As S08 was first written the rear waited out the grace or the 2 s until
the silence is called a fault: up to 4 s in the loop and up to 3 s protected. The
low-resolution file of a protected set never syncs on a count of its own while the front
leads: its count beside the bursts is the loop's too (`ClipWriter::sync_every`), so a
burst always comes first, whichever stream's fragment the engine is given first.

The low-resolution file carries no Incident hashes; the main files, which do, are in every
burst. A power-loss warning and `prepare_shutdown` sync everything as before. No journal
line names bytes that are not synced, at any step of a burst (`tests/power_cut.rs`).

`sd.write_latency_ms` is the p95 of whole fragment ops, and the front's syncing fragment now
carries the other files' syncs: on the same card the figure is about the sum of the three
syncs where it was about one of them. `slow` is judged by the share of time spent
writing, which the burst does not change. For the same reason the burst is the card
writer's longest regular op, and everything queued waits for all of it: whether the
longest single op (`pipeline.writer.slowest`) and the queue's high-water mark
(`writer.max_bytes`) went down or up with the burst is for the camera to say; the
simulation's card has no allocation table to flush.

### Write-back paced by the card writer (S15)

A `write` to the card ends when the bytes are in the page cache; the kernel sends them to
the card later. It also decides when a `write` has to sleep: once the dirty pages of the
whole system reach its limit, every program that writes waits in its `write`, the recorder
too, however little of the dirt is its own. With the stock limits that is 20 % of the
memory that is free or reclaimable at the moment, about 36 MB on this camera, and anything
that writes to the card can fill it: in the run of 21 Dec 2026 a `dd` beside the recorder
did, and one fragment write took 29.4 s (CAMERA-ISSUES R22). Two things changed, and each
can be switched back on its own, in the same image.

- **The card writer paces itself** (`writer::Writeback::Paced`, the default). A fragment
  goes to the kernel in slices of 1 MiB (`writer::SLICE_BYTES`). After each slice the card
  is asked to take the whole pages written so far (`sync_file_range` with
  `SYNC_FILE_RANGE_WRITE`), and the writer then waits for the ranges it asked for earlier,
  oldest first, until at most one slice is still on its way. The newest range is never
  waited for: the card has the next slice queued when it ends one, so a backlog drains at
  the card's own speed. recorderd so has 2 MiB at most on their way to the card, over all
  its clips (`writeback.max_held_bytes`); beside them only the last part of a page of each
  clip and its small files (journals, the GPS log) are dirty. What the card cannot take
  waits in the card writer's queue, where it is counted against the budget and dropped by
  whole GOPs past it, and not as dirty pages, where the kernel would stop the next `write`
  for as long as it sees fit. The budget is 64 MiB with the pacing
  (`writer::PACED_WRITER_BYTES`), twice that without: see "What a stalled card costs"
  below.
- **The kernel's dirty limits are bytes in a recorderd boot.** The launcher
  (`dtt-recorderd`) sets `vm.dirty_background_bytes` to 2 MiB and `vm.dirty_bytes` to
  6 MiB before it starts recorderd. The kernel throttles nobody while the total is under
  the midpoint of the two, 4 MiB: recorderd's own 2 MiB, its journals and the log daemon's
  appends are meant to stay below that, so that alone the recorder does not sleep in a
  `write` (`writeback.slice` shows whether it does). Another
  program can now have at most about 6 MiB waiting for the card, half a second of the
  card's time at 12 MB/s, where it was 36 MB and three seconds. The limits are that small
  only because recorderd paces itself: a fragment of 4.4 MB written in one go would be
  over the midpoint by itself. rcS still sets the stock ratios at every boot, and a cardv
  boot keeps them: the stock recorder was tuned with them and cannot be measured here.

The `fdatasync` calls are where they were and mean what they meant ("One sync burst per
clip set" above; `tests/power_cut.rs` runs with the pacing). A wait for write-back puts
data pages on the card, not the file's length or its clusters, so it makes nothing safe
against a power cut, and the card's steps a cut can fall between are the same ones in the
same order (`tests/paced_writeback.rs`). One thing a wait does change: on the camera's
4.9 kernel it reads a write-back error of the file and clears it, so the `fdatasync`
after it would return success for bytes that never reached the card. A wait that fails is
therefore the write error of the file its range is in: that clip fails as `write`
(`writeback.wait_errors`), whichever fragment's pacing found it, and the other clips go on.

**Switches**, all in `/data/recorder`, honoured in every image and read at recorderd's
start (os/README.md "Recorder switch"):

| Line | Effect |
|---|---|
| `writeback=paced` (the launcher's default) | the card writer paces; `recorderd run --writeback paced` |
| `writeback=kernel` | a fragment in one `write` and its write-back left to the kernel, as before S15 |
| `vm_dirty=bytes` | 2 MiB and 6 MiB; the default with `writeback=paced` |
| `vm_dirty=ratio` | `dirty_background_ratio` 5 and `dirty_ratio` 20, as rcS set them; the default with `writeback=kernel` |
| `vm_dirty=BG_KB,LIMIT_KB` | the two limits in KiB, to try others (`vm_dirty=3072,12288` is the plan's first guess) |
| `writer_mb=N` | the card writer's budget, 16 to 64 MiB (`--writer-mb`); without it 40 paced and 32 with `kernel` |

So `writeback=kernel` alone is the recorder of before S15 (the kernel's write-back, the
stock ratios, 32 MiB), and the four pairs of a comparison are two lines at most. The
launcher logs what it set
(`recorderd: write-back paced; vm.dirty_background_bytes 2048 KiB, vm.dirty_bytes 6144 KiB`)
and recorderd what it runs with (`recorderd: write-back paced: the card writer waits for
the card every 1024 KiB; the card writer's queue holds 64 MiB`). A value that is not one
of these is said in the log and the default stays.

The launcher always passes `--writeback`. A `recorderd run` that gets none leaves the
write-back to the kernel with the 32 MiB budget, and says so (`… (no --writeback: started
as before the option)`): whatever started it that way, a launcher from before the option
with this recorderd on the card for one, set no limits in bytes, and pacing under the
stock ratios is the pair expected to do worst under load (below). When that pair does run
(`vm_dirty=ratio`, a limit the launcher could not set, a start by hand), the preflight
says so in a line of its own (`recorderd: write-back paced with the kernel's dirty limit
as a ratio …`, `pipeline.preflight.writeback_note`).

**Status.** Every `status` has `pipeline.writer.writeback.mode` (`paced` or `kernel`) and
`pipeline.writer.busy` (below). With `detail` the object also has `slice_bytes`,
`max_held_bytes` (the most that was on its way at once, the newest slice included;
2,097,152 at most), `slice` (the `writev` calls of each slice: the copy into the page
cache and whatever the kernel made the `write` wait for), `start` (each request to the
card to take a range, `sync_file_range` with `SYNC_FILE_RANGE_WRITE`), `wait` (each wait
for the card) and `wait_errors`; and `pipeline.writer.vm` has the six `vm.dirty_*` values
as they are at that moment (`pipeline.preflight.vm` has them as they were at the start).
The three histograms are all of a fragment's `write` (a test holds them to it): `slice`
is time inside `write` (the copy, a sleep at the kernel's dirty limit, the file system
finding clusters), `wait` is time the card took to take bytes, and `start` is the call
between them. That call queues the pages and returns as a rule, but it goes through the
file system and the block layer and may sleep there (for a free place in the card's
request queue, or to read the part of the allocation table that says where the file's
clusters are: the review's reading and ours, not checked against the 4.9 source and not
measured); as first written it was timed by neither of the other two, so a `write` that
slept in it would have looked short in both. With `writeback=kernel` there is one `slice`
and one `start` a fragment and no `wait`.

`pipeline.writer.backlog` (with `detail`; the card writer on its thread) says how long
media waited in the queue without a break. A period begins when bytes are handed to an
idle card writer and ends when none are left: on a card that keeps up that is well under
a second, every second. `n` counts the periods of 2 s or more (`over_ms`) that have
ended; `last` is the newest of those (`ms`, `max_bytes`: the most that waited in it, the
fragment being written included, and `ago_ms`); `longest` the longest of any length;
`now` the one that is running (zeros with the queue empty). After a stall, `last.ms` is
the stall and the time the backlog took to drain, and `last.max_bytes` is that stall's
own high-water mark, which `writer.max_bytes` (the highest since the start) cannot give.

What the pacing moves in the figures that were there before, on the same card:

- `writer.write` holds the waits between a fragment's slices, time the card took, where
  it was little more than the copy. A front fragment of 4.4 MB waits for three or four
  slices, so its `write` is a few hundred milliseconds and counts among the ops over
  150 ms (`slow_ops`) as a rule. `writer.sync` is shorter by about as much: most of the
  file's bytes are on the card when its `fdatasync` starts. The sum, and with it the share
  of time the card writer is busy, should stay about where it was while every fragment
  syncs (a protected clip set). In a loop clip, which syncs every second fragment, it is
  larger by whatever the kernel used to write out by itself between two syncs (dirty
  pages above its background limit, about 9 MB with the stock ratios): the card writer
  never waited for that and waits for all of it now. The review of S15 estimates 0.6 to
  0.65 of the time paced against about 0.48 for front and rear at their ceilings on a
  card of 12 MB/s. The card does the same work either way; the figures are for the camera
  to say.
- `sd.state: slow` is judged for a write that waited for the card as for one that synced:
  by the share of the last 10 s spent writing (`pipeline.writer.busy.share`), not by its
  own time against 200 ms. Paced, that share is the share of time the card needs for the
  recording, and the line it is slow above is 0.9 (`busy.slow_above`), where it is 0.5
  with the kernel's write-back ("Storage", Write latency). One half would have been a
  false warning on a card that keeps up: the review of S15 found it, and the run of
  21 Dec shows the same figure from the other side. That run had the kernel's write-back,
  the front alone at 35 Mbit/s and no frame dropped. Where every fragment synced (an
  Event clip open), so that the share was the card's duty there too, the card writer was
  busy 0.47 and 0.55 of the time over two windows of 521 s and 411 s, and the four
  statuses taken there said `slow`; the two taken with no Event clip open said `ok`
  (0.49 and 0.39 over the windows before them, which had Event clips in them as well).
  `busy.slow_reports` counts how often the card began to count as slow since the start.
- `writer.writev.calls`: a call also ends where a slice does, so a fragment of more than
  1 MiB takes at least one call a slice. `buffers` counts a buffer cut by a slice's end
  once.

**What a stalled card costs.** Left to the kernel, a fragment that does not sync is copied
into the page cache and leaves the card writer's queue whether the card takes it or not;
the card writer stops only at the next `fdatasync`. A loop clip syncs every second
fragment, so when the card stalls right after a sync, one second of every stream is out of
the queue and waits as dirty pages: up to 7.4 MB at the default ceilings (45 and
12 Mbit/s, and 1 Mbit/s for each low-resolution stream). Paced, the card writer waits for
the card after the second megabyte of a fragment, and that fragment and everything behind
it stay in the queue's count. The same stall therefore reaches the budget up to a second
of video earlier, and GOPs are dropped that much sooner: about 0.7 s of roughly 4.7 s at
full load with a budget of 32 MiB (the review of S15; the plan's verifier had asked the
same). While every fragment syncs (a protected clip set) there is no difference: the card
writer waits in each fragment's sync either way.

The paced queue was therefore made 8 MiB larger, 40 MiB, and after the camera runs below
64 MiB: the second the page cache held
(`tests` in `writer.rs` hold a card's waits and count what stays in each queue). It is
memory only while the card is behind, and the same boot gives up more than that in dirty
pages (6 MiB where the stock ratios allowed about 36 MB). `writer_mb=32` puts the paced
recorder back on the budget of before and `writer_mb=40` gives the kernel arm the new
one, for a comparison.

How a backlog drains does not differ. In both arms the card writer gets no further than
the card takes bytes, so after a stall the queue empties at the card's speed less the
recording's rate, and a second stall before it is empty adds to what is left; with the
kernel's write-back up to that one second is in the page cache and not in the count. A
card that is busy 0.8 of the time needs four seconds for each second of stall.

`--lab-card-stall` shows none of the difference: it holds the card writer's thread while
the card is idle, which is the same in both arms ("Card stall on request"). What it does
show is the drain: `pipeline.writer.backlog.last` after each stall.

On the camera (22 Dec, lab images 1d4755f, 600f405 and 481acdd, ACCEPT with the `dd` load, card
98 % full, front only at 25 to 27 Mbit/s, 30 min each):

| run | lost frames in the 30 minutes (main + low) | slowest write | slowest `fdatasync` | queue high water | `dd` |
|---|---|---|---|---|---|
| `writeback=kernel`, queue 32 MiB | 1,125 + 3,225 | 25.2 s | 4.9 s | 35.7 MiB | 8.5 MiB/s |
| paced, queue 40 MiB | 89 + 551 | 4.95 s | 8.2 s | 43.7 MiB | 11.1 MiB/s |
| paced, `writer_mb=64` | 0 + 0 | 4.9 s | 4.6 s | 37.1 MiB | 11.1 MiB/s |
| paced, 64 MiB as the default (481acdd) | 0 + 0 | 3.0 s | 2.9 s | 35.6 MiB | 7.3 MiB/s |
| the same with cached reads, 36.0 Mbit/s (cda5b6f, 95 % full) | 0 + 0 | 3.3 s | 2.4 s | 44.7 MiB | 10.8 MiB/s |

After the 30 minutes that ACCEPT judges, the test cleans up and says Not an event for about 31
clips. Before cda5b6f the recorder then lost about 500 to 2,600 frames in every run, because
the engine moved the clips itself and took no frames meanwhile. That work is the card writer's
now ("The card writer's queue: card work only", Requests): on cda5b6f the clean-up moved 31
clips and lost none.

All four rode the 1, 2 and 2.5 s stalls without a loss. The pacing takes the 25 s
`write` away (the dirty limit, not a search for clusters, by the first of the reasons
below); the card's own stalls under the `dd` stay, up to 5 to 8 s, and only the queue
carries them: 43.7 MiB in the run that lost frames. Hence 64 MiB. The rear camera adds
about a third to the recording, and no run with it has measured the queue yet.

Before those runs, five things in it were reasoning, not measurement.
First, why the limits must be small when the recorder paces itself: while another program
keeps the card busy, the card serves what is queued roughly in the order the clusters were
allocated, and recorderd has 2 MiB in that queue, so its share of the card is about 2 MiB
over what the kernel lets the queue hold. At 6 MiB that estimate is 5 MB/s of a card that
does 12 to 13 MB/s: a little more than the front alone needs at the 35 Mbit/s of that run
(4.4 MB/s), and less than front and rear together, for which the queue's 64 MiB have to
carry the difference while the other program writes. At the plan's 12 MiB it is under
3 MB/s, and with the stock ratios far less. `writeback=paced` with `vm_dirty=ratio`
is therefore expected to be the worst of the four pairs under a load, and is there to be
measured, not used. Second, what the 29.4 s were: a `write` asleep at the dirty limit fits
(at the limit the kernel lets a writer dirty a few pages, then sleep up to 200 ms, and a
fragment is about a thousand pages), but so does a search for free clusters on a card
98 % full, whose allocation table has to be read from the card while the other program
writes. Both are time inside `write`: both show in `writeback.slice` and neither in
`writeback.wait`, which is the card taking bytes. The comparison separates them: a sleep
at the dirty limit should get short with the limit at 6 MiB, a search for clusters does
not. Where the `card-writer` thread sleeps during a long write says it directly
(`/proc/<pid>/task/<tid>/wchan`). Third, the syncs and journal appends of 5.8 and 6.5 s
in that run are close to the 5 s after which the card's I/O scheduler (`deadline`) serves
a write it has passed over, which no dirty limit changes; that has not been tested, and
nothing here sets the scheduler. Fourth, the line above which a paced card is slow. That
the share of time spent writing is the card's duty follows from the code; where a card
stands on it does not. In the run of 21 Dec (the card 98 % full) 4.43 MB/s took 0.47 to
0.55 of the card writer's time with every fragment synced. If that time goes with the
bytes, every stream at its ceiling all the time (7.4 MB/s) is 0.8 to 0.9 there, at the
line or just under it; if part of it goes with the syncs, less. A card that takes
12.5 MB/s would be near 0.6. At 0.8 a stall of one second is enough for `slow` to be said
for some seconds while the backlog drains (the model in `storage.rs`), which is true of
such a card and not a fault of the rule; whether it is wanted on the screen is for the
camera to show.
Fifth, the 8 MiB: that the paced queue holds up to a second more of a stall is read from
the code and held by a test; how often a stall on the road comes that close to the
budget, and what 40 MiB of queue do to the memory left during one, was not known (the
runs above: 43.7 MiB needed once, about 190 MB available; after
the run with 64 MiB recorderd's peak was 51 MB resident, with 167 MB available).

The plan's third part, a larger buffer for the 4K encoder's ring, is left out of this
stage.

### Direct card writing

The processor touched every video byte twice on its way to the card: a copy out of the
encoder's ring and one into the page cache. With `--card-io direct`, which `dtt-recorderd`
passes unless `/data/recorder` has `card_io=cached`, the chip's copy engine does both, and the card takes the bytes from
our memory with `O_DIRECT`. For the front and rear main files; the small stream is written as before. It
needs the kernel module `dtt_vstage` (os/board/a800s/modules/dtt_vstage/README.md), which
is in every image. If it does not load, or without the option, recorderd writes the `cached` way.

- **Frames** (`stage.rs`). A feed has the engine copy each access unit into a block of 1 MiB
  and then gives the encoder its buffer back. The first and last 16 bytes of every piece are
  compared with the encoder's. A block is free again when nobody holds a frame in it. No
  free block, a refused copy or wrong bytes: the feed copies that frame itself. After three
  bad copies in a row it always does.
- **Fragments.** The card writer has the engine join a fragment in one of two output blocks
  and writes it in pieces of 1 MiB less 8 KiB. The processor copies only what is under 16 KiB.
- **Lengths.** The init segment and every fragment are a multiple of 4096 bytes. A `free` box
  at the end of the `moov` and of each `moof` fills them up. The file is still `moof`, `mdat`,
  `moof`: all our readers pass over a box they do not know inside those.
- **Clusters** are asked for 32 MiB ahead and given back when the file is closed. After a
  power cut the card recovery gives them back.
- **Falling back.** If the module refuses anything about a file, or its sizes are not what they should be,
  the rest of that file goes through the page cache, and the file is byte for byte the same.
  An error of the card itself is one, as before.
- **A writer that is behind.** A direct write is one request that has to end before the next is
  asked for. While another program keeps the card's queue full, each waits behind all of it: with
  the acceptance run's `dd` beside it the queue reached 57 MiB and 1,754 low-resolution frames
  were dropped (22 Dec 2026; none through the page cache). So with more than 12 MiB queued the
  rest of that file goes through the page cache; the next clip begins directly again.
- **What it costs.** Up to 48 MiB of memory from the start, in place of the same frames on the
  heap, and at most 4 KiB more per fragment.

Status, `pipeline.stage` (`null` without it): `blocks`, `free` and `min_free`; `frames` and
`bytes` the engine copied; `full` (no free block), `long` (over a block), `bad`; `writes` and
`write_bytes`; `left` (files that fell back); `active` is false once the feeds copy
themselves.

### Switches for the CPU work

What recorderd may leave out to use less CPU has a switch each (`tune.rs`). Without a switch
it works as it did before the switch existed, and any switch can be set back to that. The table's
defaults are recorderd's own. On the camera `dtt-recorderd` passes
`ae=rest,engine_batch_ms=100,mic_idle=1,feed_batch_ms=100`, what the owner's camera drove with
on 24 Dec 2026 (42 minutes, no frame lost); a `tune=` line replaces that whole list, so
`tune=ae=off` turns all of it off.

| Key | Values | Default | What it is for |
|---|---|---|---|
| `ae` | `off`, `count`, `pace`, `rest` | `off` | the vendor's exposure and white balance runs: left alone, counted, fewer in steady light, or hardly any in it ("Exposure runs") |
| `display_fps` | 5–30 | 30 | pictures a second fed to the panel's preview while a camera picture shows |
| `display_off_fps` | 5–30 | 30 | the same while opaque views cover it (layout `off`); a sleeping panel keeps its own 5 |
| `engine_batch_ms` | 0–100 | 0 | how long the engine lets inputs collect before it takes them; 0: it wakes for each |
| `mic_idle` | 0, 1 | 0 | 1: the microphone is not read while sound recording is off |
| `feed_batch_ms` | 0–100 | 0 | how long a video feed leaves frames in the encoder's ring once it has emptied it; 0: it wakes for each |

Each switch has its section below: "Exposure runs" (`ae`), "The panel's frame rate"
(`display_fps`, `display_off_fps`), "Engine in batches" (`engine_batch_ms`; the video feeds'
`feed_batch_ms` too) and "Microphone unread while sound is off" (`mic_idle`).

- `recorderd run --tune ae=pace,display_fps=15`, or `tune=ae=pace,display_fps=15` in
  `/data/recorder`, which `dtt-recorderd` passes on, in every image. A list with an unknown key
  or a value outside the table is said in the log and none of it is set, by the launcher and by
  recorderd; recording starts all the same. recorderd logs what holds at the start:
  `recorderd: tune: ae=pace display_fps=15 display_off_fps=30 engine_batch_ms=0 mic_idle=0 feed_batch_ms=0`.
- `{"op":"lab_tune","set":"ae=rest"}` on the socket (framed mode; `recorderd call`) sets
  switches while recording and leaves the others; the list is taken whole or not at all.
  Without `set` it only shows. The reply has `values`, every switch, and `counters`, what the
  changes count (`ae`: "Exposure runs"). Bench runs only, by the rule of `lab_card_stall`: it answers
  `unavailable` unless recorderd runs with `--lab-card-stall` ("Card stall on request").
- The status with detail has the same `values` and `counters` as `pipeline.tune`.

### Exposure runs

`ae` (`hal/sigmastar/pace3a.rs`; feature `sigmastar`). The vendor's `libcus3a.so` runs exposure
(AE) and white balance (AWB) for every front frame on its thread `3A_Proc`, also when nothing
changes. On the camera, 22 Dec 2026, a still room: `off` 130 ms/s for that thread, `pace` 53;
38 of 31,449 AE runs changed something. `rest` has not run on the camera yet.

| Value | What it does |
|---|---|
| `off` | at the start: nothing. No function of the library is looked up, nothing is installed. Set later in a boot that has the slots in: every frame has the vendor's run and its result, as with `count` |
| `count` | the vendor's runs go through ours, which counts; nothing is left out or changed |
| `pace` | once the exposure (shutter × gains) has stayed within 2 % for 15 runs: AE in every third frame, AWB every 200 ms. A run that sees it leave the 2 % brings every frame's runs back from the next frame on |
| `rest` | as `pace`; after about two seconds of that one run of each in three seconds, and the brightness looked at in every third frame. A change of it brings an AE run in the next frame |

- **How.** The library has two slots per algorithm. At each start of the front (`iq-load`, before
  the IQ file) slot 0 gets the vendor's functions behind ours and slot 1 the same without a run.
  With slot 1 in use the library skips the algorithm, reads no statistics and writes nothing to
  the sensor. The thread `pace3a` switches between the two, half a frame after a run; it sleeps
  in the other modes. The install restarts the vendor's algorithms once, before the settings.
- **After new values two more runs always follow** before one is left out: the kernel applies
  shutter and gain when each is due, and sends both to the sensor only when a result comes.
- **Settings.** While a run is left out, or in the frame after a switch, a setting would go to the
  kernel instead of the algorithm. The IQ load, `picture_ready` and the picture part of
  `VencControl::tune` therefore run in `Pace3a::hold`: both algorithms in use and initialised,
  nothing left out until it returns. It costs at most a few frames' wait. (`mi-probe` is another
  process and only reads.) At the start of the front the hold begins before the install.
- **A setting while the front delivers no frames.** After a switch only a frame initialises the
  algorithm. If none comes within 200 ms the setting is made all the same, the log says so once,
  and `pace3a` makes the newest picture settings again as soon as both algorithms are
  initialised; nothing is left out until then. The reply says `live`, as without pacing. A front
  restart sets the picture itself.
- **What ends it by itself**, each with one log line, `recorderd: 3a: …`: another build of the
  library (the build id where it is loaded, and the place of each function; no file is read), a
  function that is missing, no run within 2 s of either step of the install, or a refused call:
  the vendor's own functions stay or go back, `state` `vendor` with `why`. No AE run for 500 ms
  after a switch although frames come: every frame has its runs until the next start of the front.
  A library started anew under a running front: the vendor's functions run again by themselves.
- **A/B in one boot.** `lab_tune` cannot install: put `tune=ae=count` (and `lab_card_stall=on`)
  in `/data/recorder`, then set `ae=off`, `count`, `pace` and `rest` while recording. From then
  on every front restart of that boot installs again, whatever `ae` is. With `ae=off` at the
  start a later value waits for the next start of the front, and the log says so.
- **Counters**, `counters.ae`, since the process started: `state` (`vendor`, `installing`,
  `installed`), `why`, `pacing` (runs are being left out now), `ae_runs`, `ae_changed` (the vendor
  marked a change), `ae_same` (marked, with the same values), `ae_skipped` (frames
  without an AE run), `awb_runs`, `awb_computed` (the vendor's AWB computes in every third call;
  while pacing it is called until it has), `parks`, `holds`, `late` (settings made without
  frames, to be made again), `guard`.
- **A look** (`rest`) is `MI_ISP_AE_GetHisto0HwStats`: 256 bytes that the kernel copies, 128
  brightness classes with the pixels in each. It is compared with the picture the rest began
  in, by how far the pixels are apart in classes on average, so lamps in a small part of the
  picture count although the mean hardly moves, and a slow drift adds up. A change is more
  than 3 % of the brightness and a quarter of a class. AWB's gains 1 % away from where the
  rest began end it too. After any of these it is paced for two seconds; if the exposure
  leaves its 2 %, every frame has its runs, as with `pace`. So a restless picture costs the
  runs of `pace` and the looks.
- **Statistics that stand still** (five equal histograms in a row) or cannot be read: no rest
  for a minute, `pace` instead. That the kernel goes on counting while no run asks for it is
  not proven: `woke.blind` would show it on the camera (V34).
- **Counters of `rest`**: `rests` (begun), `looks`, `look_us` and `look_max_us` (what they took,
  by the clock), `woke` (`light`, `colour`, `blind`), and in thousandths of a class `mean_milli`
  and `far_milli` of the last look and `far_max_milli`, the farthest that was no change.
- **There was a `filter`**, which marked a result equal to the last one as unchanged. It saved
  nothing on the camera (130.9 ms/s, 130.5 without): the kernel's `mhal.ko` writes shutter and
  gain at every result, marked or not. What saves is whole runs left out.

#### The panel's frame rate

`display_fps` is the rate at which VPE port 1 is bound to DIVP 12, the panel's preview
(`hal/panel.rs`), while the layout has a picture, `rear` included; `display_off_fps` the rate
for `off` (menus, the Speed and Clock views). `sleep` stays at 5. Recording, live view and
Android Auto take other outputs and keep theirs.

- The preview is bound again (one unbind, one bind) only when the rate changes: at the
  defaults for `sleep` and back, as before; with the two rates different also each time a menu
  opens or closes, and every unbind holds `MI_SYS`'s lock ("The `MI_SYS` lock"). Two equal
  rates leave the menus without a call.
- A front restart feeds the preview at the layout's rate at once, `sleep` too (before, at 30
  and then again at 5).
- `lab_tune` applies at once to the running panel, before it answers; while a camera restarts,
  at the end of the restart; during a display stall, at the next `video` request after it.
- `status` `display.out`: `fps` and `rear_fps` are what the previews are bound at (0: not fed).
- **Falling back.** A bind that fails at a lower rate is made again at 30, and a stall that MI
  reports while the preview is fed slower than 30 (`sleep` apart) changes nothing while it
  lasts; after either, both rates are left aside for 30 until one of them is changed. It is
  said once (`recorderd: display: display_fps=15 and display_off_fps=10 are left aside for 30
  fps …`) and `display.out.rate_error` has the reason.
- At 1080p60 the bind is still told 30 for the source, as before, so the panel probably gets
  twice the number set. Not checked.

**The delay it adds.** Calculated, not measured. The panel takes a new picture every 67 ms at
15 and every 100 ms at 10, against 33 ms: what it shows is up to that much older than the
chain itself makes it, on average 17 ms more than today at 15 and 33 ms at 10, at most 33 and
67 ms. The shell's frame buffer reaches the panel with the video frames, so menus and the
clock have the same delay.

The rear full screen has more, because the rear's pictures do not arrive together with the
front's. From reading `mi_vdisp.ko` (2.2.31ww; not seen running): VDISP puts a canvas out when
the front's picture has arrived, or 33 ms after the last one if something wakes it; a channel
with nothing new is repeated from the canvas before, not black; and of the overlay channel it
keeps up to three pictures, shows the oldest first and takes no more. With 25 rear pictures a
second against 15 canvases those three places would fill, the picture would be up to 200 ms
old, and DIVP 13 would hold on to buffers of the rear DIVP, whose output the rear encoder
records. So below 25 the rear preview's own feed (DIVP 1 → DIVP 13) has the rate of
`display_fps` too. It is bound at that rate once, whatever the layout, and again only when the
switch is changed while recording. A rear picture is then at most 147 ms old at 15 (80 ms to
the next one taken, 67 ms to the next canvas) and 220 ms at 10, against 73 ms today, plus one
canvas if VDISP has a second one waiting; to that comes what the camera, the decoder and the
panel take, as today. For someone who reverses by that picture: at 5 km/h the car goes 10 cm
in the 74 ms more at 15, 20 cm in the 147 ms more at 10.

  changes count (`engine` and `mic`, below). Bench runs only, by the rule of `lab_card_stall`:
  it answers `unavailable` unless recorderd runs with `--lab-card-stall` ("Card stall on
  request").
- The status with detail has the same `values` and `counters` as `pipeline.tune`.

### Engine in batches

The engine woke for every input: 228 times a second in the profile of 22 December (front, low
stream, sound, G-sensor, a rear without a camera), most of them to add one sample to a fragment.
With `engine_batch_ms=N` it takes everything the queue holds and then sleeps N ms (`runner.rs`
`run_engine`). Nobody is blocked on the queue then, so a feed's send wakes nobody. Order, queue
depth, byte budget and drop rules are the same; at 100 ms the queue holds about 0.6 MiB more, of
16. What is timed keeps its time: a frame has its presentation time, a motion sample and a GPS
sentence the time they were taken, and the clock is set from that.

Who cannot wait sends with `send_now`, which rings the engine's bell (`bell.rs`) behind the send:

| Rings | Why |
|---|---|
| every socket command | somebody waits for the answer |
| powerd's heat, parking, ACC and `prepare_shutdown` | its deadline |
| PMU events and power loss, a card taken out or put in | files must close |
| every read of the rear decoder (2 a second) | frames of a rear that is not recorded are not kept for later |
| the tick (1 a second), the RMC sentence of each fix (2 a second, 10 in Performance mode) | the stamp's clock and speed, a running format; the clock |
| SIGTERM and SIGINT, the end of `--seconds` | the stop |
| the queue's growth past 4 MiB, a change of a switch | |

Nothing else rings: media, G-sensor samples, other GPS sentences and the errors of a feed's
source wait up to N ms. While the card writer has a step of a request (photo, mark, Not an event,
delete), or an impact has begun and its 300 ms peak window is open, the engine wakes for each
input as without the switch (`Engine::takes_each_input`): each step's result is taken with the
next input, and the clips are protected at the same sample as before. Other results of the card
writer, the hasher and the thumbnail helper wait for the next batch; nobody waits for them.

The bell is a pipe: the engine empties it, then the queue, then polls it. A ring that comes
after the last look into the queue ends the poll, so no wake-up is lost (`Bell::pass` has the
argument). If there is no pipe, or it cannot be polled, the log says so once
(`recorderd: engine_batch_ms: …; the engine wakes for each input again`) and it does.

`feed_batch_ms=N` does the same one step earlier: a video feed takes all the frames the encoder's
ring holds, then sleeps N ms instead of waking for each (`venc.rs` `take`, `runner.rs`
`feed_batch`). The ring holds several times 100 ms of the stream, and the driver may keep 24 frames
in it (`venc.rs` `FRAMES_HELD`; its own limit is 3, exactly 100 ms, and cost 6,378 frames in the
load test of 22 Dec). Each frame is still taken by
itself (query, get, copy, release), so what is saved is the wake-ups. A feed wakes for each frame
for its first 300, after an error of its source, and while somebody watches its stream live; a
viewer who comes during the sleep gets the cached GOP at once and the next frames up to N ms
later. A frame reaches a file up to N ms later, so a power cut costs that much more; its
presentation time is the encoder's.

With `engine_batch_ms` frames of a rear without a camera on the cable stay in their feed: counted as
fed and `kept_in_feed`, shown in live view as before, their bytes added to the picture guard's at
the next presence read. Only while the engine has judged every read of the decoder that was sent,
has decided that there is no camera, and the last read found none (`runner.rs` `rear_stays`). An
engine that is behind (its start, a slow card) knows less than its queue holds, and the frames then
go behind the read that may have them recorded, as without the switch. If a rear stream has a
fault they are sent, since only a frame that reaches the engine ends it.

`counters.engine` of `lab_tune` and of `pipeline.tune`: `passes` (wake-ups with the switch on),
`inputs` they took and `max_inputs` of one, `rings` (also counted without the switch), `given_up`.

### Microphone unread while sound is off

With `audio` off the feed read the microphone all the same, 16 frames a second, and the engine
dropped them. With `mic_idle=1` the feed sleeps while the setting is off (`runner.rs`; the engine
says so at its start and at each change, saved or not) and looks once a second for a stop. The device stays on:
MI_AI calls on a disabled one crashed the library. So when sound is turned on, up to 8 frames from
before wait in it: the source takes them without waiting and drops those that ended before that
moment (`hal/sigmastar/audio.rs`), and says
`recorderd: microphone: read again after a pause: 4 old frames dropped, the first new one after 31 ms`
(figures made up). If no frame comes for 2 s it says that and gives `mic_idle` up for the run: the
microphone stays read, as without the switch. The feed's state is `idle` meanwhile, and the pause
is no gap in its times. `counters.mic`: `paused`, `pauses`, `kept_read` (given up).

Sound starts with the next clip after it is turned on, as before: a clip without a sound track gets
none.


### Forced restarts (bench runs only)

`recorderd run --lab-restart-front S[,EVERY,COUNT]` and `--lab-restart-rear S[,EVERY,COUNT]`
restart that camera's chain S seconds after the start, then COUNT − 1 more times EVERY
seconds apart (`S` alone: once, as the option was before), the way the liveness check does
after a fault (`labrestart.rs`; CAMERA-ISSUES R14 was found with it). After each restart the
thread waits until the stream's feed has taken a frame that came after it and logs

`recorderd: --lab-restart-rear: restart 3 of 20 took 612 ms; frames again 655 ms after it began`

(`NO frames within 2000 ms of its beginning` if none came, `FAILED` if the restart itself
returned an error), and at the end

`recorderd: --lab-restart-rear: 20 of 20 restarts done, 0 failed, 0 without frames within 2000 ms; slowest restart 640 ms, frames again after at most 690 ms: ok`.

(The figures in both examples are made up: they show the format.) A schedule that does not
parse ends recorderd before the cameras come up. Each restart is a hole of about its length
in that camera's recording, which the ledger reports as lost frames: that is the restart,
not the feed.

No shipped recorder restarts on a schedule. No service passes the options (`post-build.sh`
fails an image where one does); in a lab image `lab_restart_front=60,20,20` or
`lab_restart_rear=60,20,20` in `/data/recorder` does, which `dtt-recorderd` obeys only next
to `/usr/sbin/dtt-debug-lab` and only for a value of that shape. Take the line out again
after the run: it restarts in every boot.

### Card stall on request (bench runs only)

How long a card stall the pipeline rides through without losing a frame is a figure of its
own (the writer queue's budget against the bit rate), and a `dd` beside the recorder cannot
measure it: how long that stalls the card depends on the card's state and the FAT layout, so
a pass proves nothing and a fail does not repeat. `recorderd run --lab-card-stall` gives the
card writer a stall of a known length instead (`storage.rs` `LabStall`):

- `--lab-card-stall on`: the socket op `{"op":"lab_card_stall","ms":2000}` (framed mode; 1 to
  10000 ms) makes the card writer hold its next fragment write for that long, once, on its
  own thread, exactly where the simulation's slow card holds it (`Storage::after_write`). The
  write is timed with the hold, so it shows as one long `write` in `pipeline.writer`; the
  queue fills behind it and, past its budget, the engine drops whole GOPs, which the frame
  ledger names (`writer`). The reply, also without `ms`, has `pending_ms` (asked for, not yet
  taken), `stalls` and `held_ms` (taken since the start). A stall asked for before the last
  one was taken replaces it.
- `--lab-card-stall MS@S[,MS@S…]`: the same, and these stalls by themselves, `S` seconds
  after the start (a run by hand: `--seconds 300 --lab-card-stall 1000@60,2000@120,2500@180`).

It holds the writer thread, not the card: the card is idle meanwhile, so nothing piles up in
the page cache as it would behind a card that really stopped, and the first writes after the
hold are fast. It measures the ride-through of the queues, not the card. For the same reason
it cannot tell the two write-back arms apart in how long they ride a stall ("What a stalled
card costs" above): the hold is before the write in both. What it gives for each stall is
`pipeline.writer.backlog.last` in a status with detail: how long the queue held more than a
write in passing (the hold and the drain after it) and the most it held.

No shipped recorder takes it. Without the option the op answers `unavailable`. The option
comes only from the lab launcher (`dtt-lab-recorderd`, `DTT_LAB_RECORDER` images) and, in a
lab image, from `lab_card_stall=on` in `/data/recorder`, which `dtt-recorderd` obeys only
next to `/usr/sbin/dtt-debug-lab` (in no other image); `post-build.sh` fails an image whose
services ask for it. Nothing here has run on the camera yet.

### HAL

`hal/mod.rs`: `VideoSource` (access units as `nalus::NalUnits` with PTS and key flag per stream: front main
4K, front low-res, rear main 1080p, optional rear low-res), `AudioSource` (AAC or PCM),
`JpegEncoder` (thumbnail, small/large still, photo), `EncoderControl` (`set_rate`, `restart`;
there is deliberately no way to switch a channel off, D18), `GpsPort` (NMEA lines), `MotionSensor`
(g and dps samples), `Pmu` (ACC, parking, power-loss warning, battery, SD), `Storage` (root,
space, mounted, a write hook), `Clock`, `VideoOut` (the screen's video layer for shell). `hal::sim`
implements all of them for tests and `recorderd sim`.

## Clips and power safety

Every clip is one fragmented MP4 written append-only: `ftyp`+`moov` (written and fsynced when
the file is created), then one `moof`+`mdat` per fragment (0.5 s at 30 fps; audio interleaved
per fragment). Nothing earlier in the file is ever rewritten (no `mehd`, no `mfra`, no size
fix-ups), so:

- Any prefix of the file that ends at a fragment boundary is a complete, playable fMP4.
- The Incident hashes of fragments already written stay valid (API.md §9.5).

Video is `hvc1` (parameter sets in `hvcC`, stripped from samples; `hev1` selectable), 90 kHz
timescale, durations from PTS. Audio is AAC (`mp4a`+`esds`) or 16-bit PCM (`sowt`). A change of
parameter sets (resolution, after a channel restart) starts a new clip set.

**Fsync policy** (`clip::FsyncPolicy`): the init segment and directory entry on create;
`fdatasync` every 2 fragments for loop clips and every fragment for protected clips, counted
by the stream that leads the clip set, whose fragment syncs the set's files in one burst (the
low-resolution file of a protected set every second burst); everything on a power-loss
warning, on `prepare_shutdown`, and on close. What a cut without warning costs each file is
in "The card writer's queue: card work only". Directories are synced after create and delete.
After a rename the file is synced under its new name, then its new folder, then the old one
(`sys::sync_renamed`): FAT makes the new entry without a size, and a cut before the file's
inode follows would leave it empty. A temp file renamed within its folder is synced folder
first, then file: the other way round a cut in between leaves both names on the same clusters,
and the start removes every temp file that was left.

**Recovery** (`recovery.rs`, at every start and on card insertion) walks each clip it checks: box sizes,
`moof` structure, increasing `mfhd` sequence, `trun` data offsets inside the `mdat`, and every
H.265 sample's NAL length chain and NAL header (zero-filled data fails), then `ftruncate`s to the
last complete fragment. Files without a complete init segment are deleted. Only recorderd's own
clips are touched: a file that does not start with recorderd's `ftyp` (`iso5`, or a prefix of it)
is counted as `foreign` and left alone. Stock cardv writes the same names into the same folders,
and before this check recovery deleted its clips (CAMERA-ISSUES R12). Half-finished Event
moves (front moved, rear not) are completed. A file that `Event` holds with content already
stays where it is: after a cut in the middle of the rename both names are on the same clusters,
and to remove one frees both. Neither the loop nor recovery nor a mark touches such a set; for
the owner it is a protected clip by either name (Not an event answers `unavailable`, a delete
with `include_protected` takes both names). Pending Incident journals are completed and signed,
each for itself: an error is logged, the journal stays and the pass goes on. A journal is
removed only without a readable header or without a clip. One that names another key than the
camera's or another file than the clip beside it is neither signed nor removed.
Each repair is one `recover` activity entry. Another recorder's sets are never moved.

What it checks (`recovery::Scope`): the start-up pass checks only the clips that can have been
open at a cut. Clips are closed and synced at every rotation, so that is the newest own clip set
of each category (by index, plus the set of the most recently modified clip in case the index
wrapped). After a clean stop it checks none: `Engine::shutdown` and the whole-camera stop write
`<data>/recorderd-clean.json` naming each category's newest own set, and a category whose newest
set is still that one is skipped. The mark goes by names because the camera clock may be unset;
a new set (recorderd ran again, or another card) is checked. `recorderd recover` checks every
clip.

The start reads the box headers and every `moof` of a clip, and the media of its last 8
fragments (`parse::scan_tail`): a file is synced every fourth fragment at the latest.
`recorderd recover` reads all of every clip. A read error in those last fragments is a damaged
tail and is cut off; one further up leaves the file alone and is logged. The other clips are
still repaired, and the clean stop writes no mark. Boxes larger than any recorderd writes
(32 MiB for an `mdat`, 1 MiB for the others) are refused unread. A full pass reads every byte of every clip; on the camera that cost 11–19 s before the
first frame (R12).

**Card recovery** off the path to the first frame (`Config::background_recovery`, `run` on the
camera). Even the narrow start-up pass cost 1.4–6.8 s before recording in the car test of 20
Dec 2026 (1,051–1,360 clips on the card): listing the card with a `stat` per file is a linear
folder search per file on FAT, and the scan ran three times. Now:

1. Before the first clip, a **snapshot**: directory listings only (`recovery::Snapshot`,
   `storage::scan_names`), no `stat`, no file read. It gives the next clip index. The quick
   steps run on it at once (`recovery::prepare`): the snapshot's leftover temp files, and
   half-done Event moves (renames).
2. Recording starts. A `card-recovery` thread repairs the snapshot's clips that can have been
   open at the cut (`recovery::repair`, the same scope as above) and completes the Incident
   journals the snapshot holds (`incident::complete_pending_in`). It never sees a clip or
   journal of this run: they are not in the snapshot. A file the loop deletes meanwhile is
   skipped; a repair is idempotent. The thread has the lowest best-effort I/O priority. A clip
   that cannot be repaired does not keep the journals of the others from being completed: what
   was done is logged, and the clean stop tries the repairs again. The engine logs the result once a second at most
   ("card recovery (while recording): N clips checked, … ms") and writes the `recover` entry.
3. A clean stop (`shutdown`, power loss, powerd's shutdown) before the thread has reported runs
   the repair itself before it writes the clean-stop mark, so the mark can never hide a clip
   the cut left open. If that repair fails, the mark is removed and the next start checks again.

Simulations and tests run the whole pass in `Engine::open` unless `SimSpec::background_recovery`
is set (`tests/background_recovery.rs`). `run` logs the uptime at its start, at "recording" and
at the first clip ("first clip open at uptime X s"; README "Boot to recording" below).

**I/O priorities** (`sys::set_io_priority`, Linux `ioprio_set`): engine realtime class level 4
(falls back to best effort 0), hasher and card recovery best effort 7, other threads unchanged.

**The card at the start.** The engine looks for a card when it opens, and the card watcher reports
changes from when it starts, a moment later. So the engine looks once more 5 s after its first
tick and takes a difference as a card put in or taken out.

## Storage

- Names from `dtt_core::media` (CONTRACTS "Clip name"); the camera letter `F`/`B`, low-res in
  `.s_<Camera>`, thumbnails in `.t_<Camera>`, hashes in `.h_<Camera>`. Folders `Normal`,
  `Event` (EV impact, MK marked), `Parking` (PA), `Photo` (PH). One clip set (front, front
  low-res, rear) shares one index and start time; the front main stream leads rotation at key
  frames (`clip_length_s`, 60/120/180 s).
- **Loop** (`storage::make_room`): before each set and every 10 s, free space must be at least
  64 MB plus 1.5 clip sets at the measured bit rate (`need`). A pass reads the card's free
  space; only when that is short does it list the card, by name, and it sizes no file.
  Oldest sets go first (by index), only
  `Normal`/`Parking`/`Lapse` sets that are not EV/MK and contain no open file. `Event` and
  `Photo` are never deleted by the loop. Clips that are not recorderd's own (stock cardv's,
  `storage::set_is_own`: not every `.mp4` starts with recorderd's `ftyp`) go only from
  `Normal`, oldest first as cardv does; in `Event`, `Photo`, `Parking` and `Lapse` they are
  never deleted (owner decision, CAMERA-ISSUES R12; `tests/foreign_clips.rs`). If nothing deletable is left and free space is under
  64 MB, recording stops with `sd.state: full`, `loop_ok: false` and a `storage` event
  (`low_space`). `sd.free_bytes` is reported with 64 MB hysteresis so it does not chatter.
- **Reserve.** With `need` alone a full 119 GB card stays about 99.6 % full, and a new clip
  has only the gaps the last deleted ones left to go into. So the loop also works toward a
  reserve of 5 % of the card (the owner's decision, 21 Dec 2026; what it gains on the
  camera is still to be measured; `storage::reserve_of`; with `--sd-quota-mb`, 5 % of the
  quota), gradually: a pass
  deletes at most one clip set beyond what `need` takes, so a card that was full gives the
  reserve up over some minutes of passes and not in one long one. The reserve is spare
  room and nothing more: `loop_ok`, the `low_space` event and the stop at the floor are
  judged against `need` as before. When a pass finds no set it may delete for the reserve
  (only protected clips and the open set are left), the passes ask for `need` alone until
  the next clip set starts, so such a card is listed once per clip set and not every 10 s.
  The reserve never takes the loop's last minutes: a set goes for it only while at least
  ten minutes of closed loop clip sets stay behind (`storage::RESERVE_KEEPS_US`,
  `storage::reserve_keeps`: 10 sets of 1 min clips, 5 of 2 min, 4 of 3 min; counted from
  the names of the listing, and a Parking or Lapse set counts only if it is recorderd's
  own, which the pass reads from its head only when the `Normal` sets are too few to
  decide). Without that, a card whose protected clips and other files leave less than
  5 % free had every loop clip set deleted as soon as the next one had started, and held
  at most one closed set beside the one being written (found in review; after a power
  cut the next start deleted the minutes before the cut, a set every 10 s). `need` is not
  held by it: space
  the recording itself needs is taken from the oldest set as before, down to the last.
  A card held short of its reserve this way records as on any other full card and
  `loop_ok` stays true; `pipeline.loop` says `reserve_held: true` with `keep_sets` and
  `loop_sets`, and once for a card (at the start, when one is put in, after a format) the
  log has a line `recorderd: loop: … the reserve leaves the newest 10 …` and the activity
  log an entry of kind `loop` (`reserve: "held"`, `loop_sets`, `keep_sets`, `free_bytes`,
  `reserve_bytes`). The reserve is in `pipeline.loop.reserve_bytes`, with
  `free_bytes`, `deleted_for_reserve` and `reserve_waits`; a pass that deleted for it has
  `for_reserve` in its `delete` activity entry. `status.sd` (API.md) is unchanged.
- **The owner's shares** (`cardspace.rs`, settings `card_event_*` and `card_parking_*`, API.md
  §10.1; `tests/card_space.rs`). Off by default, and then none of this runs. With a share for
  parking clips the loop leaves them to it (`make_room_beside`). A look at the shares
  (`card shares`, on the card writer) is due when a clip set starts, after a delete and after a
  settings change: it lists the folders of the kinds that have a share, sizes each closed set
  once (at most 40 sets a look, one look a tick, so a full card is counted over some seconds),
  and deletes at most two sets a look of a kind that overwrites, until the next clip set fits.
  Not deleted: the stock recorder's clips (they don't count either), open sets, the newest six,
  which the engine has in memory, and a set with a second name after a power cut. An event set
  goes as with the owner's delete: hashing stopped, manifests removed, an entry in the activity
  log (`delete`, `card_space: true`).
  A kind that keeps its clips stops growing when its share is full, or when the card is held
  short of its reserve (the loop is down to its last ten minutes): then a parked set is a
  `Normal` one, and an impact or a mark protects nothing and says so. An event under way is
  still saved whole, so a share can be exceeded by a clip set or two. Recording never stops for
  a share: at most 80 % are given away, and when a loop pass finds nothing normal to delete, the
  oldest parking and then event clips of a kind that overwrites go (`cardspace::squeeze`). What
  can still fill the card is what could before: photos and other files, which nobody deletes.
  Status: `pipeline.card_space`. Cost: about 100 bytes of memory a set, and a listing of the
  one or two folders per clip set.
- **Other files and cardv.** Stock cardv unmounts a card that holds too much it does not own
  (CAMERA-ISSUES S13). recorderd's clips in the card root are in cardv's folders with cardv's
  names; a lab run under `--sd /mnt/mmc/dtt-test/<run>` is not, and the loop never deletes
  outside its `--sd` directory. So a lab run must be pulled and deleted before cardv records
  again (docs/RECORDERD-VALIDATION.md "Ground rules"); `--sd-quota-mb` keeps a long run's
  folder bounded. A quota below what the loop needs (the 64 MB floor plus 2.5 clip sets at the
  current front mode's bit-rate ceilings, low-res streams at 1 Mbit/s: about 1030 MB at 4K,
  45 + 8 Mbit/s and 60 s clips) is raised to it at the start and after a settings change, with a
  stderr line and a `settings` activity entry (`sd_quota_mb` `{from, to}`, reason
  `below_loop_minimum`); it is never lowered (CAMERA-ISSUES R17).
- **Stops are logged.** A stop for a full card is a `stop` activity entry with `reason: sd_full`
  and the message; a card error (open, write, sync, close, space) is a `fault` entry with
  `sd: error`, at most one per 5 minutes. A clip whose create fails is removed again, so the
  retry at the next key frame can use its name. `sd.state` is `error` from a failed open, write or
  sync until a main stream's fragment is written to a file opened after it.
- **A failed write or sync** ends that file: the card writer takes nothing more for it. For a
  main stream the next clip set is brought forward to the leader's next key frame, so one
  error costs about a GOP and not the rest of the clip; at most once per 10 s, so a card that
  fails every write does not start a clip set at every key frame. A low-resolution file that
  failed waits for the next set. A file that did not open is tried again at the stream's next
  key frame.
- **After a stop for a full card** the recorder records again by itself once there is room: when
  the owner deletes a clip or says Not an event (a loop pass then finds the room, or a clip set
  it may delete now), after a format, and when another card is put in. The resume is a `record`
  entry with `reason: sd_room` in the first case. The owner's own stop (`record_stop`) holds
  through all of these, also when the pass that finds the card full is still on its way as it
  is made. A format that fails and leaves no card mounted is the same: recording
  goes on when a card is put in. A card put in starts with an empty list of clip sets, since
  the numbers of an empty card start again at 1.
- **Write latency**: each fragment write (write + any fsync, on the card writer; for the fragment
  that leads a sync burst, the syncs of the set's other files too) is timed; `sd.write_latency_ms` is
  the p95 of the last 64 writes; above 200 ms (camweb's `SD_LATENCY_LIMIT_MS`) the card is
  `slow`, a `slow_writes` event goes out once, and stills refresh every 5 s instead of 3.
  A write that synced, or that waited for the card between its slices (paced write-back),
  is not slow by its own time: those are judged by the share of the last 10 s spent
  writing. Left to the kernel the line is one half (of the time between the first and the
  last write of those 10 s); paced it is nine tenths of the 10 s themselves, because there
  the share is the card's duty in every clip ("What the pacing moves" above).
  `pipeline.writer.busy` has the share, the line and how often the state went to `slow`.

## Events and evidence

- **G-sensor** (`gsensor.rs`): gravity is tracked with a 2 s low-pass, an impact is the dynamic
  magnitude over the threshold, peak taken over 300 ms, then 5 s cooldown. Thresholds are
  settings: driving `low`/`mid`/`high` = 2.0/1.5/1.0 g, parking 0.8/0.5/0.3 g, or `off`. These
  numbers are placeholders until Phase 0 G-sensor traces (open question).
- **Impact**: protects `event_pre_s` before and `event_post_s` after (defaults 10/10) as EV.
  **Mark this moment**: `mark` protects around `at` (Unix seconds, now if it is not given; pre
  0–60 s, post 10–60 s), as EV with the reason `marked`. `at` more than 300 s ahead is
  `invalid_value`; a time to come protects the sets of that time once they start, not the ones
  before. A window that is over and overlaps no clip is `not_found`. The last six clip sets
  are in memory; for a window that starts before them the card writer lists the card by name
  and protects the sets of that time, also those of an earlier start. A set ends where the
  next one starts, or, if none follows, at its last fragment. The reply to a window that only
  the card can answer waits for it; the hashing of these clips follows, one clip at a time
  from their box headers. Clips that are not fragmented (stock cardv's) are protected and get
  no manifest. Sets that overlap a
  window move to `Event` with their code (rename of files, thumbnails and low-res; the open
  set's files are renamed in place). **Not an event** moves EV/MK sets back to `Normal`, stops
  their hashing and removes their manifests; at most 500 sets at a time (`too_large`). The card
  writer does it, one set at a time, and then the answer goes out. A set that is being
  recorded goes on under its new name. Each file is synced after its rename, then the folder it went to, then the one it left.
- **Incident hashing** (API.md §9.5): the fragments of a protected clip being written are
  hashed by the hasher thread from the bytes that were written (`live`); fragments already on
  the card when the impact came, and any that did not fit in the hasher's memory, are read
  back (`catch_up`). Every hash is appended to a journal (`.manifest.partial`) once its bytes
  are synced and before the manifest exists, so a power cut costs at most hashing again: the
  next start finishes the journal against the recovered file and signs it ("Incident hashing:
  the hasher and the journal" above). The manifest is dtt-core's `Manifest` plus one additive field,
  `clock` (camera clock, its source and validity, GPS UTC and camera − GPS in ms), so a viewer
  can see how far the camera clock was from GPS time. Signed with the device key from
  `/data/camweb/device.json`, the key camweb gives the phone when it is paired (`identity.rs`;
  `<data>/device.json` where camweb has no directory: bench runs, simulations). Whoever starts
  first creates it, atomically, for camweb's user. A damaged file is not touched and does not
  stop the recorder: it signs with `/data/device.json` then and logs a `fault` entry with
  `device_key`. A factory reset gives camweb a new key. recorderd looks at the start of each
  clip set whether the file has changed (one `stat`) and only then reads it again: clips
  protected from then on carry the new key and camera id. A manifest begun before is finished
  with the key its header names, and does not verify with the key the phone gets at the new
  pairing. A journal of the old key that is still on the card at the next start stays there
  unsigned.
- **Activity log** (S11, `activity.rs`, `/data/activity.jsonl`): every delete, format, Not an
  event, protect, mark, settings change, time change, start/stop, recovery and channel fault is a
  hash-chained line; signed checkpoints every 64 entries and at start and stop let a phone that
  remembers the newest checkpoint detect a rollback. `activity_verify` and `recorderd
  verify-log` check it. Someone with the camera in hand (the device key is on it) can rewrite
  the whole log; the chain protects against edits through the API and partial tampering.
  `/data` is small, so the log is two files at most: past 512 KiB (looked at when recorderd
  starts and when a checkpoint is due) the file becomes `activity.1.jsonl`, in place of the one
  before it, and a new chain starts. Its first entry (`rotate`) is signed and names the last
  sequence number and hash of the old file. The same happens when the log's checkpoints are
  another device key's, at the start or when the key changes. `verify-log` and `activity_verify` check the current
  file. The log never stops the recorder: a file that cannot be read is moved to
  `activity.bad.jsonl` and a new one started (the `boot` entry says so), and an entry that
  cannot be written (`/data` full) is reported on stderr and in `pipeline.activity_error`, with
  the file cut back to its last whole entry.
- **Clock**: recorderd keeps UTC. Until the clock is valid (`time` from camweb, or ntp), the
  first GPS fix sets it; GPS time is also recorded beside the camera clock in every manifest and
  in activity entries (`gps_at`). A fix within 2 s of a valid clock changes nothing, but the first
  one of a run makes `gps` the clock's source and sets `gps_agrees` in the `clock` reply, so
  camweb can tell a clock that is right from one nobody has set.
- **GPS log**: `GPSData<n>.txt` in the stock line format and units (CONTRACTS "GPS log": column 5
  the heading in 0.01°, column 6 the speed in cm/s, `ts` UTC), one line per second with a fix;
  `a1`–`a3` are the strongest G-sensor reading in that second. Retention
  (`gps_log_days`) counts back from the newest log, so a clock set too far ahead deletes
  nothing.

## D18: the rear camera never turns off on its own

`policy.rs` holds the only rate table; every change sets both channels:

| Heat step (powerd) | Front | Rear |
|---|---|---|
| 0 | 45 Mbit/s, 30 fps | 8 Mbit/s, 30 fps |
| 1 | 40 Mbit/s, 30 fps | 6 Mbit/s, 30 fps |
| 2 | 30 Mbit/s, 30 fps | 6 Mbit/s, 15 fps |
| 3 | 30 Mbit/s, 15 fps | 4 Mbit/s, 15 fps |
| parking (any step, capped) | ≤ 8 Mbit/s, ≤ 15 fps | ≤ 4 Mbit/s, 15 fps |

The front column is in 4K30 terms. Other front modes scale it (`FrontConfig::scale_bitrate`,
`scale_fps`; tests `heat_steps_per_mode`): bit rate × the mode's normal rate / 45 Mbit/s, frame
rate × the mode's rate / 30, never above the sensor or below 15 fps. 1080p60 (normal 20
Mbit/s, GOP 60 = 1 s): step 0 20 Mbit/s 60 fps, step 1 17.8 Mbit/s 60 fps, step 2 13.3 Mbit/s
60 fps, step 3 13.3 Mbit/s 30 fps, parking 3.6 Mbit/s 30 fps. 1080p60 moves half the pixels of
4K30 (124 against 249 Mpixel/s), so it keeps 60 fps one step longer than 4K keeps 30. The
sensor and ISP keep the mode's rate at every step; a lower encode rate re-binds the encoder's
source so MI_SYS drops the frames (`pipeline::set_rate`; not yet run on the camera). A setting
changed while the rates are lowered (hot or parked) is followed by the lowered rates again: one
that writes an encoder's rate control writes the owner's bit rate. A rate asked for while a
camera is down is what its next restart starts it with. The rear
stays 1080p30 (D18), and the front low stream (live view, phone) stays at 30 fps in every mode.

From docs/research/picture-quality.md §5 (front resolution and parking time-lapse changes need
the real VENC and are not modelled). The rear never goes below 15 fps or 0 bit/s; there is no
setting, command or heat action that turns it off. If the rear (or any configured stream)
delivers nothing for 2 s while recording, that is a fault: its file is closed complete, a
`recording_error` event and a `fault` activity entry go out, `cameras.rear.state` is
`no_signal`, and the camera is restarted every 5 s (its whole chain, so once for all of its
silent streams); when frames return, a `recovered` entry is
logged and the rear rejoins at the next clip set. The stream's feed thread outlives the fault
and every restart, whatever its reads return meanwhile ("Feed errors and channel restarts";
`tests/d18_rear_feed.rs`). "Delivers" counts what reaches the feed thread,
queued or dropped, so an engine that falls behind is not taken for a silent encoder
(CAMERA-ISSUES R13). Closing a clip never reads it back: the writer's own fragment list is kept.
A whole-camera stop (owner `record_stop`, power
loss, powerd's shutdown, card full) stops front and rear together.

### Rear camera on the cable (CAMERA-ISSUES R19)

D18 is about a connected camera. With no camera on the cable there is nothing to record: the
TP9950 still sends a uniform dark frame at 25 fps, which recorderd used to write as rear clips
for ever. `presence.rs` decides whether a camera is there, the way stock cardv does
(`vifDetectTask`, from its disassembly and the vendor `tp9950_MIPI.ko`, read offline):

- **Signal.** `MI_SNR_GetAnadecSrcAttr(pad 1, plane 0, ..)`, word 0. The tp9950 driver
  (`pCus_BT656_GetSrcAttr`) reads TP9950 register 0x01: video loss (bit 7) → 1, both lock bits
  (6 and 5) → 2, neither after three reads 40 ms apart → 1, I2C failure → 0. Nothing else in
  the structure is written. Right after the bring-up the decoder has not locked yet, so the
  single read logged there (`rear MI_SNR_GetAnadecSrcAttr = 0x0: 00000001 …`) is 1 with and
  without a camera.
- **Polling.** A thread reads it every 500 ms (cardv: 300 ms) into the engine queue, from the
  bring-up on (before the engine opens, so the first read comes before the first rear frame).
  It holds the backend's rear lock, so a rear restart (D18 fault path) is never asked mid-way.
- **Debounce.** Connected after 1 s of status 2 (cardv: five more reads over 0.5 s); not
  connected after 2 s of anything else, and not before 5 s of polling (the first lock).
  A failed read breaks the run. Guard: a rear stream above 16 kB/s is a picture and counts as
  connected whatever the status (the no-signal frame encodes to about 2.3 kB/s, run28), so a
  status that never says 2 cannot cost real footage.
- **Recording.** Rear frames go to clips only while connected, or when no status ever came
  (no poller). While the first decision is pending nothing rear is written (before its lock
  the decoder sends only its no-signal frame). Not connected: the rear file closes (complete,
  as at a fault), no rear file opens, the pipeline keeps running (VIF, DIVP, encoder, the
  screen's preview chain), the liveness check still sees frames, so there is no fault and no
  restart. Connected again: the rear joins the open set at its next key frame if it has no
  file there, else a new set starts at the front's next key frame (one file per stream and
  set, as after a fault).
- **Reported.** `cameras.rear.state` is `absent` (the API's "not connected": the shell's ring
  and "not connected", the app's "Rear not connected", camweb refuses rear live view with 503
  `camera_unavailable`); rear stills and the rear photo are refused; a `camera` activity entry
  `{camera: rear, state: connected|not_connected, decoder_status, bytes_per_s, by_picture}` and
  a stderr line at each decision. Prompts `rear_lost` (connected → not connected) and
  `rear_back` (back again) play from the voice pack through the speaker at `speaker_volume`
  (needs `--audio-socket`, which starts the speaker), each at most once a minute, never for
  the first decision after the start.
- **Checking it on the camera.** `recorderd rear-probe` (read-only, beside the running
  recorder) prints the status word, the rear encoder's bit rate, TP9950 register 0x01 over
  I2C (`--i2c BUS` or `--i2c scan`) and the VIF counters (`--vif`) every 500 ms.

## Socket

`/tmp/recorderd.sock`, mode 0600, at most 16 connections (CONTRACTS "Local services"). The first
byte of a connection selects its mode.

A connection that keeps its place must use it: the first request must come within 10 s, and the
rest of a request within 10 s of its first byte; after its first request a connection may idle as
long as it likes. A client that takes nothing for 5 s is given up. A request frame is at most
128 KiB (a longer one is answered `too_large` and the connection closed); the 16 MiB of
`MAX_FRAME` is what a client accepts, for stills.

### Line mode (shell)

One command per line (≤ 256 bytes), one JSON line back: `{"ok":true,…}` or
`{"ok":false,"error":"<code>","message":"…"}`.

| Command | Reply |
|---|---|
| `status` | `{"ok":true,"data":{"recording":…,"cameras":…,"sd":…,"gps":…},"display":{…}}` (API.md §5.2 shapes; `display` below) |
| `subscribe` | `{"type":"snapshot","data":{…}}`, then `{"type":"state","data":{<changed sections>}}` and `{"type":"event","data":{"kind":…}}` (API.md §5.3, no `seq`/`history_id`) |
| `photo` | `{"ok":true,"clip_id":…}`; JPEG from both cameras into `Photo/<Camera>` |
| `mark` | `{"ok":true,"moment_id":…,"clip_ids_pending":true}`; 30 s before and after |
| `mic on` / `mic off` | the `audio` setting; takes effect from the next clip |
| `video front+rear` / `video front+rear-high` / `video front` / `video rear` / `video off` / `video sleep` | what the screen's video layer shows (the rear picture at CONTRACTS "Rear picture-in-picture"); recording is unaffected. With `--display` no layout change but one to another frame rate touches the MI chain: the front preview is bound at start and stays bound, `off` relies on the shell's opaque views (CAMERA-ISSUES R18). `sleep` is `off` with the panel blanked: VPE port 1 → DIVP 12 is bound again at 5 fps instead of 30 (one unbind, one bind; the rest of the chain stays), and any other layout binds it back at its rate before it answers: 30, or what `display_fps` and `display_off_fps` say ("The panel's frame rate"; `status` `display.out.slow`, `sleeps`, `fps`; `hal/panel.rs`). `rear` answers `unsupported` unless `run --display --display-rear` built the rear full screen (below; `unavailable` while the rear camera restarts or its preview failed); the inset layouts show the front alone. A layout with a picture answers `unavailable` while the preview is down or a display stall is active |

`display` in `status` (both modes; not an API.md section): `layout` (the last `video` asked for,
or `null`) and `out`, `null` without `--display`, else `running`, `preview`
(`running`/`suspended` during a front restart/`failed`, with `preview_error`), `stall` (the
last stall MI reported about VDISP, DISP or the display's DIVPs 12/14/15: `active` (a report in
the last 30 s), `module`, `stuck_ms`, `since_s_ago`, `last_report_s_ago`, `reports`, `line`; or
`null`), `stalls` (since start), `restart_reports` (reports within 15 s of a front restart,
not counted as stalls), `rear` (the rear full screen: `off` without `--display-rear`,
`waiting` for the rear camera, `ready`, `shown`, `suspended` during a rear restart, `failed`
with `rear_error`), `rear_switches` (VDISP channel 16 calls since start), `slow` and `sleeps`
(`sleep`), and `fps`, `rear_fps` and `rate_error` ("The panel's frame rate"). The first report of each stall is logged as `recorderd: display stalled:
…`; recorderd reads them from `/dev/kmsg`.

### Rear full screen on the camera display (`--display-rear`)

The shell's rear viewer (hold PHOTO on the Stopped screen) asks for `video rear`. With
`run --display --display-rear` (the wrapper passes it for `display_rear=on` in `/data/recorder`;
off by default until the camera passes the test below, RECORDERD-VALIDATION V8r) recorderd builds
cardv's picture-in-picture chain once, at the whole canvas: rear DIVP 1 (the rear encoder's
source) → DIVP 13 (896×512) → VDISP input channel 16, which VDISP draws over channel 0 (the
front). It is bound at start and stays bound; `video rear` enables channel 16 and a front layout
disables it (`MI_VDISP_EnableInputChannel` / `DisableInputChannel`, one call per change, never a
bind or unbind). Channel 0 and the front preview are never touched, so VDISP always has the
front as a source (CAMERA-ISSUES R18). A rear restart (the no-video watchdog) hides the rear and
unbinds DIVP 1 → DIVP 13 before the rear pipeline is destroyed, and binds it again after. Any
failed rear call leaves the rear `failed` (refused, the front shows) until the next rear restart.
Its rate and its delay with `display_fps` below 25: "The panel's frame rate".
Code: `hal/panel.rs` (the state machine, unit tests), `hal/sigmastar/display.rs` (MI calls).

What only the camera can show: that VDISP composites channel 16 over channel 0 at the whole
canvas with cardv's channel words; that a bound but disabled channel 16 drops DIVP 13's frames
without holding the rear DIVP's buffers (the rear encoder shares DIVP 1's output, so a held
buffer would cost rear frames); and that enabling or disabling channel 16 while VDISP runs never
stalls it.

On-camera test (main runs it; rear camera connected with a picture):

1. Bench, cardv stopped, no shell (the hw-test builds the display itself):
   `dmesg -c >/dev/null; recorderd hw-test --seconds 120 --out /mnt/mmc/dtt-test/rear-display --rear-display 50`.
   Its log has `recorderd: display: rear preview bound (DIVP 13 → VDISP channel 16)` once and no
   `recorderd: display stalled` or `recorderd: display: rear …: …` line. The report's
   `rear_display`: `toggles` 50, `calls_ok` 100, `failed` `[]`, `slowest_call_ms` under 50,
   `health.rear` `ready`, `health.rear_switches` 100, `health.stalls` 0. The rear stream's
   `fps_by_pts` within 0.5 of a run without `--rear-display` (25) and `max_pts_gap_ms` under
   100. Then `dmesg | grep -c "output not finished"` and `dmesg | grep -c "no wakeup event"`
   both print 0. On the panel: the rear picture fills the screen every other 1.08 s, the right
   way up, and the front shows in between.
2. Switch boot: add `display_rear=on` to `/data/recorder` (beside `recorder=recorderd`) and
   reboot. The service log has `recorderd: display_rear=on`,
   `recorderd: --display-rear: rear preview on VDISP channel 16` and the `rear preview bound`
   line; `recorderd call '{"op":"status"}'` shows `display.out.rear` `ready`.
3. 50 front ↔ rear toggles over the socket, with the shell stopped so its polls do not ask for
   its own layout in between (`dtt-supervisor ctl stop ui`; reboot afterwards):

   ```sh
   dmesg | grep -c "output not finished"     # 0
   i=0; while [ $i -lt 50 ]; do
     recorderd call '{"op":"video","layout":"rear"}'; sleep 1
     recorderd call '{"op":"video","layout":"front+rear-high"}'; sleep 1
     i=$((i+1))
   done
   dmesg | grep -c "output not finished"     # still 0
   dmesg | grep -c "no wakeup event"         # 0
   recorderd call '{"op":"status"}'          # display.out: rear ready, rear_switches 100, stalls 0
   ```

   Every `video` reply is `{"ok":true…}`. Recording: no `fault` line in `/data/activity.jsonl`
   during the loop, and the rear clip spanning it has no PTS gap (ffprobe).
4. With the shell (reboot): Stopped screen, hold PHOTO (rear full screen, `REAR` in the band),
   any key back, 20 times; then open and close the menu once. The panel never freezes (the
   clock moves), and `dmesg | grep -c "output not finished"` stays 0.
5. If any step fails: remove `display_rear=on` (the default leaves the panel as before) and
   bring back the step's log lines and `dmesg`.

recorderd publishes only `recording`, `cameras`, `sd` and `gps`; `power` and `thermal` are
powerd's.

### Framed mode (camweb)

A connection whose first byte is `0x10` uses frames `[kind u8][length u32 BE][payload]`, the
live-stream framing of API.md §7, so camweb forwards live frames unchanged.

| Kind | Direction | Payload |
|---|---|---|
| 1–5 | recorderd → camweb | API.md §7 live frames (1 meta, 2 init, 3 fragment, 4 error, 5 key-frame fragment), after `live` |
| `0x10` | camweb → recorderd | request JSON `{"op":…}` |
| `0x11` | recorderd → camweb | response JSON: `{"ok":true,…}` or `{"error":{"code","message","details"?}}` (API.md §2.3) |
| `0x12` | recorderd → camweb | binary body after a response with `"length"` (stills) |
| `0x13` | recorderd → camweb | push JSON after `subscribe` |

| `op` | Request fields | Response |
|---|---|---|
| `hello` | – | `proto` (1), `server`, `version`, `features` |
| `status` | `detail`? | `status` (API.md §5.2 sections owned by recorderd, `pipeline`: see "Drops and stalls" and "Instruments", and `heat_step`: powerd's heat step as a number, 0 to 3, which is not in the pushes). With `detail: true` the `pipeline` object carries the instruments' tables too; camweb asks for them only for the diagnostics bundle |
| `subscribe` | – | `{"ok":true}`, then pushes `snapshot`, `state`, `event`, `clock` (`{utc, source}` when the clock is set), `heartbeat` every 15 s of silence, `lost` if the client fell 256 messages behind (resubscribe) |
| `live` | `camera` | `{"ok":true}` then live frames until the connection closes; error frame (kind 4) `unavailable` after 5 s without video, `slow_client` if it falls behind its queue; `too_many_viewers` (4 per camera). A viewer starts with the GOP so far; if the camera's newest frame is over 2 s old, with the next key frame instead. Front = low-res stream; rear = rear low-res if present, else rear main (API.md Q7) |
| `still` | `camera`, `size` (`small`/`large`), `if_none_match` | `etag`, `captured_at`, `refresh_s` (3, or 5 on a slow card), `not_modified`, `length`, then a `0x12` JPEG unless not modified. At most one hardware encode per second per camera and size |
| `mark` | `at`?, `pre_s` (0–60), `post_s` (10–60), `by`? | `moment_id`, `clip_ids_pending` (API.md §9.1) |
| `moments` | – | `items` |
| `not_event` | `ids`, `by`? | `moved` {old id: new id}, `failed` {id: error}, when the card writer has done all of them. `unavailable` for a set of which a file could not be moved, or that a power cut left in `Normal` too; `sd_busy`, `sd_missing` for what a format or a pulled card left undone |
| `delete` | `paths`?, `ids`?, `include_protected`, `by`? | `deleted`, `failed` (`file_in_use` with `retry_after_s`, `protected`, `not_found`, `sd_busy`, `sd_missing`), when the card writer has done all of them |
| `open_files` | – | `open`: paths being written (camweb refuses downloads of them as API.md §8 says) |
| `settings_get` | – | `schema`, `values` (API.md §11 shapes; ids below) |
| `settings_patch` | `values`, `by`? | `applied`; all-or-nothing, `unknown_setting`/`invalid_value` with per-id `details` |
| `action` | `name` (`record_start`, `record_stop`, `photo`, `format_sd`: on the card's own mount point the whole card is formatted FAT32 as `DTTOS` on a `card-format` thread, `sd.state` `formatting` meanwhile, recording back from clip 1 (docs/API.md §10.2; a lab folder only loses recorderd's folders), `reset_settings`: every setting to its default, for camweb's factory reset), `by`? | per action |
| `time` | `utc_offset_s`, `source`, `by`? | after camweb sets the system clock (UTC) and the zone file (API.md §10.3): zone for clip names and the burn-in, source. The clock is never shifted (CONTRACTS "Camera clock") |
| `clock` | | `camera_utc`, `camera_valid`, `camera_source`, `gps_utc`?, `camera_minus_gps_ms`?, `gps_sets` (clock sets from GPS in this run; camweb asks at start and after a clock jump), `gps_agrees` (a fix of this run agreed with the clock) |
| `activity_verify` | – | the verification report (head, entries, checkpoints) |
| `heat` | `step` | `step`; normally from powerd, kept for tests and Phase 1 tooling |
| `video` | `layout` | as in line mode |
| `prepare_shutdown` | `reason` | `closed`; as powerd's handshake |
| `lab_tune` | `set`? (`KEY=VALUE[,KEY=VALUE…]`) | bench runs only ("Switches for the CPU work"): `values`, `counters`; `invalid_value` and nothing set if any of the list is wrong; `unavailable` as `lab_card_stall` |
| `lab_card_stall` | `ms`? (1–10000) | bench runs only ("Card stall on request"): `pending_ms`, `stalls`, `held_ms`; `unavailable` unless recorderd runs with `--lab-card-stall` |

Settings ids: `clip_length_s` (60/120/180), `audio`, `gsensor_sensitivity`,
`gsensor_parking_sensitivity` (`off`/`low`/`mid`/`high`), `event_pre_s` (0–30), `event_post_s`
(5–30), `gps_log_days` (0/7/30/90), and with the `encryption` feature `encryption`. There is no
rear-camera setting (D18).

### With powerd

recorderd connects to `/tmp/powerd.sock` (`--powerd`), sends `participate recorderd` and
`subscribe`, and maps `thermal.step` to the D18 rate table and `power.parking`/`power.acc` to
parking recording. On `prepare_shutdown` it flushes, fsyncs and closes every clip (front and
rear together), checkpoints the activity log, and answers `ready` within `deadline_ms`; Incident
manifests still being hashed are finished from their journals at the next start, so the
handshake waits for the hasher only for the hashes of the fragments written last, and for at
most 300 ms ("Incident hashing: the hasher and the journal"). It retries the connection every
2 s.

### Audio socket (G3)

`--audio-socket /tmp/recorderd-audio.sock` serves the speaker to other services (speedcamd),
exactly as speedcam/README.md "recorderd audio socket" defines it (`src/speaker.rs`): one
request per connection, the line `{"op":"play","volume":1-100,"bytes":N[,"force":true]}` then N
bytes of WAV (PCM s16le, mono, 16 kHz, N ≤ 524,288); one reply line once the clip is queued,
`{"ok":true,"duration_ms":D,"volume":applied}` or `{"ok":false,"error":"speaker_off"|"busy"|
"bad_clip"|"invalid_value"|"unavailable","message":…}`. The level is the lower of `volume` and
the `speaker_volume` setting (0/40/70/100; 0 refuses unless `force`), at speedcam's scale
(100 → 0 dB, 70 → -10, 40 → -20, 1 → -33), applied to the samples. One clip plays, one waits;
recording, the microphone and the clips are never touched. On the camera the player is MI_AO
in cardv's set-up (`hal/sigmastar/sound.rs`, trace1) with the amplifier on GPIO 8 only while a
clip plays. A speaker that does not open, a socket that cannot be made or a missing group is
logged and never stops recording. recorderd's own rear prompts (`rear_lost`, `rear_back`, R19)
use the same player: the clip from `/data/camweb/voice/active.dttvoice`, else the built-in
`/customer/.dtt/voice/en.dttvoice`, read on a thread of its own, at the `speaker_volume`
setting (0: nothing plays).

## CPU and memory (simulation)

`recorderd sim --seconds 300 --impact 70:3.0` (release, macOS arm64 host, 1280×720 front and
rear plus 640×360 low-res at 30 fps, AAC): 5 clip sets, 15 files, 900 fragments, 149 MB, 2
signed manifests; process CPU (all threads) 0.7–1.1 s for 300 simulated seconds across runs
(0.23–0.35 % of one core), max RSS 12.4–12.6 MiB, `write_latency_ms` p95 about 6 ms; all 15
files pass `ffprobe -count_frames`. With `--audio pcm --power-loss 100`, recording stops at
100 s with 6 complete files (HEVC + `pcm_s16le`) and both Event manifests signed.

`run` and `sim` start with `mallopt(M_ARENA_MAX, 2)` (glibc): in a switch boot (sw3, 18 threads) recorderd held 16 malloc arenas of about 1 MB each, RSS 21–27 MB against about 10 MB before the speaker, audio-socket and card-watch threads. The simulation is single-threaded and shows no difference (8.2 MiB either way, Linux aarch64); measure it on the camera.

This is not the camera. On the SSC8629G (2× Cortex-A7, no SHA extensions) the costs that scale
with bit rate are: one copy of each access unit into its MP4 sample (about 6.6 MB/s
at 45 + 8 Mbit/s; the two further copies at the fragment cut are gone since S14), SHA-256 of protected clips (all of it on the hasher thread at nice 10
since S04; NEON-less SHA-256 on an A7 is in the tens of MB/s, so hashing a 53 Mbit/s Event
clip could take a noticeable share of one core while protected), and fsyncs. Phase 0 step 6
measures the CPU budget (PLAN §7, < 15 %); measure these on the device before relying on them.
Memory is bounded by the queue (16 MB of media), the writer's budget, the hasher's 8 MiB of
fragments not hashed yet (or one fragment, where a front second is larger: up to 10 MB at
the 80 Mbit/s setting), the live GOP cache (≤ 300 access units per camera; a live stream's
feed holds at most 9 more while its camera's lock is held) and one fragment per open file.

## SigmaStar integration

Nothing in this repository comes from the SigmaStar SDK or from 70mai firmware. The MI
structures are hand-written `#[repr(C)]` declarations (`hal/sigmastar/types.rs`) for only the
calls recorderd makes, written with reference to OpenIPC divinus (`src/hal/star/i6_*.h`, MIT,
commit 72ba36f; attribution in the file header), with field names of our own. The camera's own
libraries are opened at run time with `dlopen` from `/customer/.vendor/lib` (`dl.rs`); nothing
vendor-made is linked, copied or committed. No SigmaStar header and no GPL source was used
(OpenIPC/research `star/include/infinity6e` holds SigmaStar's headers: cited, never read for
this). Evidence about the stock recorder comes from the stock image read read-only and from the
live camera (`mi-probe`, `/proc/mi_modules`, cardv's memory read through `/proc/PID/mem`).
The three `MI_SYS` functions of the cached ring read (`hal/sigmastar/ringmap.rs`) are declared
from that evidence alone: where the stock libraries' code takes each argument ("Cached ring
read").

**Libc and build.** The MI libraries are glibc 2.30 armhf, so the camera binary is a dynamic
glibc build: `cargo zigbuild --target armv7-unknown-linux-gnueabihf.2.30`, `-C
target-cpu=cortex-a7`, rpath `/customer/.vendor/lib` (`build.sh`). It needs only `libc`,
`libm`, `libpthread` and `libdl` itself (`DT_NEEDED`; `tests/camera_binary.rs` checks every
camera build, `build.sh` runs it). The musl build stays as the no-camera build check.

**Client subcommands** (`call`, `verify-log`, `recover`, `ab-crops`, the usage text) never load
the MI libraries: only `run`, `mi-probe`, `rear-probe`, `hw-test` and `ab-test` call
`dl::allow_mi_libraries`, and `dl::Libs::open` / `api::api` refuse otherwise (unit test
`libraries_are_refused_unless_allowed`). The car test of 20 Dec 2026 read the SD log's
`CUS3A ver …` / `Load iq file /bootconfig/iqfile/iqfile0.bin` lines at each `recorderd call` as
a client loading the libraries. It was not: those lines are in the service log of the recording
recorderd (a client's output goes to the SSH session), and the binary's `DT_NEEDED` holds the C
library only. They came from the settings the calls changed: every tuning call re-set the VPE
channel parameters, which re-initialised the ISP with the default IQ file (Picture quality,
below).

**In the image.** `os/build.sh` builds it with `build.sh` and every image carries it as
`/usr/bin/recorderd`; it runs only when the recorder switch selects it (`/data/recorder`,
os/README.md "Recorder switch"), as the `recorderd` service through `/usr/sbin/dtt-recorderd`
(bring-up, card mount, `run --data /data --socket /tmp/recorderd.sock --socket-group dtt-ctl
--powerd ... --audio-socket /tmp/recorderd-audio.sock --audio-socket-group dtt-audio`; the
socket is 0660 group `dtt-ctl` so camweb, not root, can call it, and the audio socket 0660 group
`dtt-audio` for speedcamd). The service
starts once per boot; if recorderd exits, the supervisor reboots the camera, and two boots in a
row in which it does not run 120 s fall back to cardv.

**Load order** (`dl::LIBS`): `libcam_os_wrapper`, `libmi_common`, `libmi_sys`, `libispalgo`,
`libcus3a` (global scope before the ISP library resolves its imports), `libmi_isp`,
`libmi_sensor`, `libmi_vif`, `libmi_vpe`, `libmi_divp`, `libmi_venc`, `libmi_ai`,
`libmi_disp`, `libmi_rgn`.

**Structures.** Sizes are pinned by `const` assertions for the 32-bit build and were checked on
the camera with `mi-probe` (cardv's live configuration read through the MI getters into
sentinel-filled buffers) and by first light:

| Structure | Size | Notes |
|---|---|---|
| `ChnPort` | 16 | module, dev, chn, port |
| `SnrRes` / `SnrPad` / `SnrPlane` | 52 / 52 / 72 | `GetPadInfo` gives the VIF interface and the MIPI YUV order |
| `VifDev` / `VifPadMux` / `VifPort` | 52 / 8 / 32 | dev attr filled as cardv does: interface from the pad, edge 2, tail 0 (tail 1 → "workmode 3, multidevmap 1, not support") |
| `VpeChn` | 108 | the i6 layout: run mode at 24 (real-time 0x18), sensor 1-based at 12, ISP block at 28–36, LDC at 100, port mode at 104. `MI_VPE_GetChannelAttr` returns a different, shifted layout: a read-back is not a create template |
| `VpeParam` / `VpePort` | 28 / 16 | 3DNR level in the parameters |
| `DivpChn` / `DivpPort` | 32 / 16 | rear scaler |
| `VencChn` (`VencAttr` 40 + `VencRc` 36) | 76 | H.265 CBR/VBR/AVBR layouts |
| `VencStream` / `VencPack` / `VencStat` | 64 / 168 / 40 | packets read with `GetFd` + `poll` |
| `VencJpegAttr` (in `VencAttr`) / `VencJpegParam` | 32 / 136 | JPEG channels: fixed quality 60 |
| `IspExpoLimit` | 32 | AE limits |
| `AiAttr` | 44 | cardv's live attributes (`mi-probe`); the frame structure is picked at run time (Audio) |
| `RgnAttr` / `RgnBitmap` / `RgnChnAttr` / `RgnPalette` | 16 / 16 / 40 / 1024 | burn-in; **not yet checked on the camera** |

**Pipeline** (`pipeline.rs`). Pad map `[{0,0xff},{0xff,0xff},{1,0xff}]` (VIF dev 0 = front pad
0, VIF dev 2 = rear pad 1), the same as cardv's `g_vifParam` (read from its memory: front
real-time RGB at 30 fps; rear camera index 1, VIF dev 2, pad 1, frame mode, VIF chn 8, 25 fps,
UYVY). Front: SNR 0 (IMX415, mode by size and fps) → VIF dev 0 → VPE chn 0 real-time → port 0
main (VENC 0) and port 2 low-res (VENC 2). The front must start first (its real-time VIF needs
pipe 0; rear first gives "_mi_vif_GetFreePipeId: chn0, need use pipe 0"). The IQ file
(`/bootconfig/iqfile/imx415_api.bin`) loads once the ISP has processed frames
(`load_iq_when_ready`), at the bring-up and again after every front restart, followed each time
by the picture settings: destroying the VPE channel drops both (CAMERA-ISSUES R14). Rear: SNR 1 (TP9950) → VIF dev 2 chn 8 → DIVP chn 1 → VENC 1.

**Stills** (`jpeg.rs`), after cardv's JPEG channels (it has four, quality 50–60): VENC 4 on
the 640×360 port (small stills and clip thumbnails; thumbnails are not scaled further), VENC 5
on VPE port 1 at 1280×720 (large stills), VENC 6 on the 4K port (photos, with the burn-in), VENC
7 on the rear DIVP output (every rear size, 1080p). Each is bound but only receives pictures
while a still is taken (start, one picture, stop; 1.5 s deadline). A JPEG channel that fails
costs stills only. `hw-test` takes one of each after its measurement window. Bench, 19 Dec
(run19): front small 640×360 15 KB in 29 ms, large 1280×720 43 KB in 102 ms, 4K photo 337 KB
in 63 ms, all correct pictures; rear none (no rear frames then, CAMERA-ISSUES R7). Since the
rear bind fix (run28) the rear small still comes too (33 KB, a dark frame: no rear camera).

**First light** (bench, 19 Dec, run7–run13 in `~/a800s-dtt-build/recorderd-hw/`): front 4K
H.265 at 29.9–30 fps and about 36 Mbit/s, low-res 0.65–0.8 Mbit/s, 603 frames each decoded
cleanly by ffprobe, colour right and upright (`run7/front-main-300.png`); IQ load on the first
try; bring-up 540–670 ms; CPU about 25–29 % system, a third of one core for the process; SoC
74–77 °C, NTC 45–46 °C.

**Rear.** Fixed 19 Dec (CAMERA-ISSUES R7): recorderd bound the rear from VIF device 0, cardv
from device 2; since 9db6749 the rear delivers 1080p25, also with no camera on the cable (a
uniform dark frame). Whether a camera is there comes from the decoder's status word, polled as
cardv's `vifDetectTask` does ("Rear camera on the cable" above, R19). A rear whose frames stop
is a reported fault (D18: event, `cameras.rear.state = no_signal`, retry every 5 s) while the
front keeps recording, and its burn-in regions come back with it.

### Boot to recording

Owner requirement: the first frame on the card at least as soon as stock cardv (under 5 s from
power-on). The car test of 20 Dec 2026 measured 8.2–13.6 s of uptime to recorderd's
"recording" line (boots 135–141). Uptime starts at the kernel; the boot loaders before it are
the same for stock and DTT OS and not in these numbers. The SD log copies once a second, so its
stamps bound each step to about a second; the stamps below make the next boot exact.

| Stage | Measured (uptime, s) | Now | Budget for 5 s |
|---|---|---|---|
| Kernel, rcS, supervisor start | 2.02–2.14 | unchanged | 2.0 |
| `dtt-recorderd`: vendor bring-up (modules, panel probe, `/misc`), NTC, `/misc` unmount, card mount, checksum | 2.6–3.4 (recorderd started at 4.7–5.5) | `/misc` unmount and checksum in the background; the card looked for every 0.1 s instead of every second | 1.7 |
| recorderd: card recovery | 1.37–6.78 | off the path: a names-only snapshot, the repairs on a thread (Card recovery) | 0.1 |
| recorderd: MI bring-up (`Backend::start`) | 0.86–1.06 | unchanged | 1.0 |
| recorderd: microphone, engine, devices and socket | 0.19–0.22 | unchanged; no 3DNR write after the engine opens (it re-initialised the ISP) | 0.2 |
| First clip open | right after "recording" | stamped | – |

Estimate with these changes: first clip at about 6–7 s of uptime; the remaining gap to 5 s is in
the vendor bring-up stage, which the new stamps split (`recorderd: [4.31 s] vendor bring-up
done`, `[..] card mounted after N polls`, `[..] recording into`, then recorderd's `started at
uptime`, `recording at uptime`, `first clip open at uptime`). Next candidates, in order of
expected gain: start recorderd's MI bring-up while the card is still being mounted (it needs the
card only at the engine), load the SD driver first in `bringup.sh` (`tools/fwpack`) so the card
is ready when the rest is, and keep the shell's boot screen (`ui`) from competing for the CPU
during the bring-up. Wi-Fi, camweb, speedcamd and the updater already wait for the first clip
(`/tmp/recorderd_rec`).

### GPS and G-sensor

`recorderd run` takes over the GPS UART the way DECISIONS D20 plans for Phase 2: it runs the
same mux cardv-wrapper runs in Phase 1 (`perf::muxd`, 115200 8N1, without a cardv pty), which
serves `/tmp/gps.sock` to perfd and holds the fix-rate leases, and reads NMEA from that socket
like any other client with a lease of its own (5 Hz by default, `--gps-hz`, so the stamp's speed keeps up with the car; Performance mode
holds its own 10 Hz lease while it is in use, and then every client gets 10 Hz; never
`$PCAS00`). With no cardv to feed, the mux also has the chip send only what is read: GGA and
RMC every epoch, GSA once a second, GSV every tenth epoch. The UART driver takes an interrupt
per byte, and the chip's own set at 10 Hz was 6.1 KB/s (camera, 22 Dec 2026). The chip starts at 9600 baud after power-on and only `$PCAS01,5` (normally
cardv's) moves it to 115200, which 10 Hz needs; with no cardv, recorderd sends `$PCAS01,5` at
9600, waits until it is out and switches the UART to 115200 before the mux starts (a chip
already at 115200 ignores it). Camera, lab15. It refuses to start a second mux: if something answers on `/tmp/gps.sock`
(cardv-wrapper's `--gps-mux`, lab15 on) or another process holds `/dev/ttyS3`, its moved node
`/dev/dtt-gps-uart` or the pty the link points at, it reports that and stays a client. A
`/dev/ttyS3` left moved by a cardv-wrapper that died is put back first. The
G-sensor is the MC3413 on i2c-2 at 0x4c, read the way perfd reads it (`perf::accel::i2c`):
sample registers only, never a write, because `comGsnr.ko` owns its configuration (32 Hz,
±2 g, the parking wake interrupt). Either failing leaves recording running without it. Both are
built and host-tested (the socket client) but not yet run on the camera.

### Live settings

Settings are served on the socket (`settings` / `settings_patch`; camweb proxies them). Each
has `apply: live` or `restart` in the schema. A patch answers `{"applied": {id:
live|restart|failed}, "failed": {id: reason}}`; a camera-tuning change is pushed to the encoder
and ISP at once (`EncoderControl::tune`). The SigmaStar backend touches only the hardware whose
value changed (`plan_tune`): a picture setting writes ISP tables only, never an encoder or the
VPE channel, so it neither interrupts the video nor starts a new clip; an encoder's rate
control is written only when that encoder's settings changed, and the heat policy's rates are
re-applied only when a bit-rate ceiling moved (`tests/live_settings.rs`). An encoder change that
makes the encoder emit new parameter sets still starts a new clip set (an `hvc1` file has one
set of them). Heat steps and parking still lower the bit rate below the user's ceiling; the
rear never drops below 2 Mbit/s and has no off switch (D18).

| Group | Setting | Apply | How |
|---|---|---|---|
| Video | `front_mode` (2160p30 default, 1440p30) | restart | sensor mode at recorderd's next pipeline start (its own restart, never cardv's). 1080p60 is hidden while it records at 30 fps (CAMERA-ISSUES R11): not in the schema, refused, and a stored 1080p60 loads as 2160p30; bench runs use `run --lab-front-mode 1080p60` |
| Video | `front_bitrate_mbps` (8–80, default 45), `front_rate_control` (vbr/cbr/avbr), `front_gop` (15/30/60), `front_qp_min`/`front_qp_max` | live | `MI_VENC_SetChnAttr` rate control. Bit rate in 4K30 terms and GOP in 30 fps frames, scaled to the running mode (1080p60: 45 → 20 Mbit/s, GOP 30 → 60 frames = 1 s) |
| Video | `front_mirror`, `front_flip` | live | `MI_SNR_SetOrien` |
| Video | `rear_bitrate_mbps` (2–16, default 12), `rear_rate_control`, `rear_gop` (25/50), `rear_mirror` | live (while the rear runs) | VENC 1, DIVP mirror |
| Picture | `picture_preset` (stock/sharper/night/custom) | live | sets the values below; changing one of them makes it `custom`. No preset changes the 3DNR level |
| Picture | `sharpness` (default 40), `saturation`, `contrast`, `brightness` (0–100, 50 = the IQ file's own value) | live | scales the ISP IQ tables read after the IQ load (`isp.rs`) |
| Picture | `denoise_temporal` | restart | VPE 3DNR level (25–50 = cardv's level 1, 70 = 3), set when the front pipeline starts (recorderd's start, or a fault restart). Set live it stopped the front video (Picture quality) |
| Picture | `ev_comp` (±6 thirds), `anti_flicker` (`off`/`50`/`60`, default `50`; camweb sets it from the phone's country, API.md §10.3), `ae_max_shutter_us`, `ae_max_gain` | live | AE: EV compensation, flicker, exposure limit |
| Burn-in | `burnin_logo`, `burnin_datetime`, `burnin_speed`, `burnin_gps`, `burnin_background`, `burnin_date_format`, `burnin_time_format`, `burnin_speed_unit` | live | redrawn at the next second |
| Burn-in | `burnin_performance` (default on) | live | the performance card (below) shows or goes within a second |
| Recording | `clip_length_s`, `audio` | live (next clip) | |
| Events, Privacy | sensitivities, protect windows, `gps_log_days` | live | |

Not exposed: spatial NR, WDR and gamma. Their IQ tables are readable (`ab-test` writes all of
them to `isp-tables.json`) but which bytes are the strengths is not known yet; they get settings
once an A/B run shows it. The byte positions used for sharpness (bytes 0–1 of each 74-byte set)
are confirmed: the owner's night tuning (below) saw them change the picture. Saturation (byte 0
of each 24-byte set) is still provisional.

### Picture quality

Stock cardv records the front as H.265 VBR, 30 Mbit/s maximum, QP 20–44, GOP 30 (VENC 0
attributes read live). Its clip `lab11-082638F.mp4` averages **20.2 Mbit/s** (median I frame
258 kB, P frame 77 kB). Our first-light clips average **36.2 Mbit/s** with a 45 Mbit/s ceiling
(median I 408 kB, P 127 kB); the scenes differ, so this is not yet a like-for-like comparison.
The default ceiling (45 vs stock 30) is an owner decision; the SD write budget holds it.

What tuning can win and what it cannot (expectations until a distant-scene A/B run measures
them): the IMX415 is 1/2.8" with 1.45 µm pixels, so low-light noise, dynamic range and the
lens's corner softness are fixed by the hardware. Tuning can win in encoder bit rate and QP
limits (fine texture in motion, which the stock QP 44 ceiling gives away), in the balance of
sharpening against noise reduction (less smearing of plates and signs in daylight, at the cost
of grain), and at night in a shorter longest exposure (less motion blur, more noise). The bench
camera faces a mat a few centimetres away, which says nothing about sharpness: the A/B harness
needs a distant, detailed scene.

**Night tuning, measured (owner, in the car, 20 Dec 2026).** Front at night, 4K frames, lit
detail (sign text, number plates) compared crop by crop:

| Variable | Tried | Finding | Default now |
|---|---|---|---|
| Exposure | stock vs +1 EV, 1/60 s shutter cap, 64× gain cap | the camera's own exposure kept lit text and plates best; +1 EV and the caps lost to it | stock and night: no EV offset, no shutter or gain cap |
| Sharpening | 35, 40, 50 (IQ file), 65 | 65 adds halos; 35–40 keeps text legible with less speckle | `stock` 40, `night` 35, custom default 40 |
| Temporal NR | 30, 50, 70 | 70 smears text (a 35 % loss on the text measure); 30 and 50 measure the same | every preset 50 (3DNR level 1, as cardv) |
| Rear bit rate | 12 Mbit/s live | kept | default 12 (was 8) |

The owner's live settings then were ev_comp 0, ae_max_shutter_us 0, ae_max_gain 0,
denoise_temporal 50, sharpness 40, contrast/brightness/saturation 50, front_qp_min 20,
rear_bitrate_mbps 12, anti_flicker 50. The `night` preset is now the camera's exposure with the
low end of the legible sharpening (35) and saturation 45 (less colour noise); it used to be
+⅓ EV, a 1/60 s cap, 16× gain and NR 70, each of which the measurements argue against. `sharper`
(70) is unchanged but sits above the sharpening where halos appeared; treat it as a bench
variant.

**Why the noise filter is not live.** Changing `denoise_temporal` (or a preset with another
level) stopped the front for 1.6–2.3 s each time (activity log: `fault lost front-main`, then
`recovered`, after `picture_preset` → `stock` three times and `denoise_temporal` 50 → 70 once).
The backend set the level with `MI_VPE_SetChannelParam` on the running VPE channel, and it did
so on every tuning call, whatever changed. The service log shows the ISP starting over at those
moments without a restart of ours (`CUS3A ver`, `MI_ISP_CUS3A_Enable`, `Load iq file
.../iqfile0.bin`, `ae_init`), and the kernel log `vpe SclReal mode NO frame done more than 3
seconds`; without the fault restart that reloads it, the front then ran on the default
`iqfile0.bin` instead of `imx415_api.bin`. stock cardv sets the level once, at start (`-N 1`).
So the level is now set only when the front pipeline starts, and a settings change never calls
`MI_VPE_SetChannelParam`. (Confirmed: the call on every change, the stall after the level
changes, the ISP log lines without a restart of ours. Not proven on the bench: that the same
call with an unchanged level also re-initialises the ISP; it no longer happens either way.)

**A/B harness.** `recorderd ab-test` (camera, cardv stopped) brings the front up once, writes
the IQ tables to `isp-tables.json`, then records each variant for `--seconds` after `--settle`
seconds as `<n>-<name>.h265` (presets, or `label:id=v,id=v` with setting ids; a variant with
another `denoise_temporal` level restarts the front pipeline first). `recorderd
ab-crops --in DIR` (Mac, ffmpeg) extracts frame N of each clip and puts 640×360 crops at 100 %
side by side: centre, left edge and top-right corner (`crops-*.png`, `crops.json`).

### Burn-in (hardware OSD)

The stamp and the logo are burned into the **main** streams through MI_RGN: front on VPE chn 0
port 0, rear on the rear DIVP channel. The low-res streams stay clean: they feed the live view
and the phone, which draws its own overlay, so a burned-in stamp would show twice.

- **Look**: the Dots "Clean" render. A rounded card at the bottom left with the speed (big
  numerals, unit beside), a divider, then time over date and, when on, the position; the DTT
  lockup (mark, "DTT", "OS" in blue) in its own card at the bottom right. Background
  Translucent (black at 10/15 alpha, default), Solid, or None (text with a thin dark outline).
  Drawn for 1080p (rear), at twice the size for the 4K front.
- **Elements** are separate settings: logo and date/time on, speed and coordinates off by
  default (owner decision pending). Date `text` ("Sat 19 Dec 2026", default), `ymd`, `dmy`,
  `mdy`; time 24 h (default) or 12 h; km/h or mph. No clock: "--:--:--" and "Clock not set";
  no fix: "--" and "No GPS fix".
- **Font**: Google Sans Flex (OFL, the app's font) and the shell's Google Sans lockup,
  rasterised at build time (`build.rs`, ab_glyph + tiny-skia) into a 192 KB table; digits use
  a fixed advance so the stamp does not jitter. The camera never rasterises a font.
- **Drawing**: ARGB4444 on the CPU, on an `osd` thread (the engine only posts a frame). The
  engine posts a whole frame once a second and, between them, every GPS fix whose speed reads
  differently on the stamp (`Engine::post_speed`), so the stamp's speed moves at the GNSS rate
  like the performance card's, with no more delay. Both round the same way
  (`perfcard::speed_text`, whole numbers) from the same RMC speed of the same receiver, so they
  agree; the stamp does not take the card's figure (the card can show a test's own unit, and
  perfd's hop would add a step). Each card is a scene of text items: a change repaints the
  rectangles of the characters that differ, composed exactly from every item meeting them
  (pixel-identical to a whole redraw, `stamp_redraws_only_the_line_that_changed`,
  `copied_digits_match_a_full_draw`), and a character drawn once is copied after that. The
  speed's cell is "888" wide and the unit sits at a fixed x, so the layout does not move from 0
  to 299 km/h or in mph. Stamps and card reach MI_RGN through the region's canvas (below), the
  rectangles placed and mirrored as the region needs; the logo is drawn only when its settings
  or region change. A region grows to the largest card seen and is recreated only on growth or
  a settings change. Regions are removed before their channel stops or restarts (CAMERA-ISSUES
  R5) and come back after; any RGN failure loses the burn-in only.
- **Targets** use MI_RGN's own module numbering (`types::rgn_mod`: VPE 0, DIVP 1, LDC 2), not
  the system ids used for binds. With the system ids every attach failed with 0xa0032003
  ("Get ch port List fail", CAMERA-ISSUES R10). Confirmed on the camera in run33: all four
  regions attach (front VPE and rear DIVP) and the front clip shows both cards.
- **To measure on the camera**: the x/y alignment rules (x is kept a multiple of 16, y even),
  the overlay budget (below) and the indexed formats' picture. A G-circle is not built.
- **Performance card** (`burnin_performance`, on by default; `src/perfcard.rs`, `osd.rs`
  `PerfPainter`, `rgn.rs`): while a Performance test is armed, waiting or timing, for 10 s
  after its result (even if it is cancelled meanwhile), and while a lap session is open, a
  third card in the same look (fonts, palette, the `burnin_background` style) sits at the top
  left of the **front main stream only**, as its own region (handle 4), so the stamp and the
  logo are untouched. Not on the rear: the rear looks backwards, and a second card would double
  the RGN work for little use. It shows:
  - tests: the test name in its own unit (`0–100 km/h`, `1/4 mile`) and the state word
    (STOP / SLOW DOWN / SPEED UP / CALIBRATE amber, NO GPS red, READY green, TIMING blue; after
    the result its quality, GOOD white, FAIR amber, POOR red); the speed big, in the test's unit
    (km/h or mph; the burn-in's unit when the test has none); the timer in hundredths (grey
    `0.00` until it starts, blue while timing, the result in white); split rows for distance
    tests at the drag-strip marks they pass (60 ft, 330 ft, 1/8 mile, 1000 ft, …, at most four),
    interpolated between live samples (display only; the saved result keeps perfd's figures).
    Speed tests have no splits.
  - laps: `LAPS` / TO THE LINE before the first crossing, then `LAP n`, TIMING, the lap clock
    (`m:ss.hh`), the delta to the reference (`−0.42` green ahead, `+0.42` red behind), and
    LAST and BEST rows; speed in the burn-in's unit.

  **Feed.** A `perf-feed` thread subscribes to perfd (`subscribe live` on
  `--perfd-socket`, default `/tmp/perfd.sock`) only while recording with the setting on. It
  never sends `hold` and never asks the supervisor to start perfd: perfd runs on demand (the
  shell's Timing screen, the app, an armed test or a lap session keep it), and a subscriber
  alone does not. While perfd is not there the feed tries again every 2 s (looking
  twice a second whether the run ended) and shows no card; a closed feed hides the card at once. `--perfd-socket none` leaves it out.

  **Drawing.** The card's speed, timer and delta change at the sample rate (10 Hz, or what
  perfd's lease gives); the painter keeps the card's ARGB4444 bitmap and redraws only those
  cells, and within a cell only the columns of the characters that changed when the text
  lines up with the old one (tabular digits; a new length, a delta changing colour or the
  outline style redraw the cell), composited straight to ARGB4444 over the flat background.
  The result is pixel-identical to a whole redraw (`perf_cells_match_a_full_draw`); the rest
  of the card is drawn only when the state changes. The card reaches MI_RGN the way stock cardv draws its own OSD:
  `MI_RGN_GetCanvasInfo` maps the region's buffer, recorderd copies in only the rectangles that
  changed since that buffer (known by its physical address) was last written, and
  `MI_RGN_UpdateCanvas` follows every successful `GetCanvasInfo`, on a region recorderd made at
  exactly the card's size and only while it is attached. The struct layout is cardv's (checked
  at compile time for the camera); the answer must name the region's size, ARGB4444 and a
  stride of at least two bytes a pixel, or the card goes through `MI_RGN_SetBitMap` of the
  whole bitmap for the rest of the run (logged once). Measured at 4K on the camera (20 Dec,
  simulated drive): with `SetBitMap` of whole cells, about 20 to 28 ms a draw and 8 to 10 % of
  a core over the stamp's 14 % while the numbers moved at 10 Hz; through the canvas the MI_RGN
  part fell to 2.3 ms a draw, the painting being the rest, which the character-only redraw and
  the direct compositing cut about four times (host timing). The stamp and the card
  share one mailbox to the `osd` thread, each slot keeping only its newest value, so neither
  waits for or drops the other. Every 30 s the thread logs the card's draws, their mean time
  and the part of it in MI_RGN, and the longest (`recorderd: performance card: …`); the period
  starts at the first draw; the stamps log the same (`recorderd: stamp: …`), and both lines say
  the KB and canvas updates a draw handed to MI_RGN. An RGN error on the card hides it for 10 s
  (then it tries again) and touches nothing else; recording never waits for the card.
- **Overlay budget**: every burn-in together (front stamp, logo and card, rear stamp and logo)
  stays under **2 % of one core: 20 ms of CPU a second**, counting the `osd` and `perf-feed`
  threads' user and system time (their MI_RGN ioctls run in them) and any work the ioctls hand
  to kernel threads, in the worst case: both cameras, the speed changing with every fix at
  10 Hz, a lap card whose clock, delta and speed change with every sample
  (`hal/sigmastar/osdload.rs`). What each element hands MI_RGN a second there, single canvas
  buffer (`overlay_budget` test, which bounds these figures in CI):

  | Element | Canvas updates/s | ARGB4444 KB/s | I8 KB/s | I4 KB/s |
  |---|---|---|---|---|
  | Front stamp (4K, a digit ≈ 19 KB) | 10 | 245 | 123 | 62 |
  | Rear stamp (1080p) | 10 | 61 | 30 | 15 |
  | Performance card (4K: speed, lap clock, delta) | 10 | 467 | 233 | 118 |
  | Logos, time and position | 0 (ride on a fix) | 0 | 0 | 0 |
  | **Total** | **30** | **772** | **386** | **195** |

  A double-buffered canvas doubles the bytes (each buffer catches up with the fix before). Idle
  (parked, stamp only): 2 updates and 5 KB a second. Painting is mostly copying: 8.6 K pixels a
  second are composed, the rest are characters copied. The CPU of painting and copying, counted
  under `qemu-arm -cpu cortex-a7` (`tools/bench/osd-insns.sh`): **3.2 M instructions a
  second** for ARGB4444 (stamps 0.7 M, card 1.0 M, the card's feed 0.2 M, copying and
  bookkeeping 1.2 M), 5.0 M for I8 and 5.9 M for I4: a character copied from a sprite takes
  the sprite's palette indices, made once per format, so only composed pixels and I4's
  alignment pixels are looked up, and I4 packs four indices from one word. At 1.0 GHz and
  1.0–1.5 cycles an instruction ARGB4444 is 3.2–4.8 ms a second, leaving 15 ms a second for
  the 30 ioctl pairs and 772 KB; I4 spends about 3 ms more for a quarter of the bytes. Which
  one fits depends on what MI_RGN
  costs per update and per byte (its canvas may be uncached, and `UpdateCanvas` may flush the
  whole region), which only the camera can say. Earlier evidence (20 Dec drive, older code
  copying whole changed spans): the MI_RGN part of a card draw was 0.9–2.0 ms wall; if that
  were all CPU, ARGB4444 would not fit and I4 would.

  Faster code was weighed against fewer bytes. recorderd at opt-level 3 instead of the
  workspace's "z" takes 18 % off ARGB4444 and 16 % off the indexed formats, but makes the
  camera binary 557 KB larger (1.78 → 2.33 MB, +176 KB compressed with xz -9) in a 9 MiB
  slot: not taken. No assembly (D3) and no NEON intrinsics either: what is left is libc's
  memcpy (glibc's is already NEON on the camera), a lookup in a 64 K-entry table (NEON's
  table lookup reaches 32 bytes) and the I4 packing, now about 1.5 instructions a pixel.
  Cutting what is touched (dirty characters, sprites, single-copy rows) is what moved the
  numbers: the worst case started at 7.4 M instructions a second.

  `--osd-format i8|i4|i4hi` writes the stamps and the card into I8 or I4 regions through one
  palette given to `MI_RGN_Init` (`hal/sigmastar/palette.rs`; I4 is what stock cardv draws
  its stamps with, format 3 through the canvas). I4's 16 colours keep every solid colour exact
  and give white and grey text one step of edge; coloured text gets hard edges. `i4hi` puts the
  left pixel in the high nibble, in case the picture shows pixel pairs swapped. Not yet seen on
  the camera: the default stays ARGB4444 until it is.

  **On the camera** (lab boot, cardv never ran; about 2.5 minutes a run):

  ```sh
  for f in argb4444 i4; do /mnt/mmc/dtt-lab/recorderd hw-test --seconds 60 --osd-load worst --osd-format $f --rgn-bench --no-mic --no-jpeg; done 2>/dev/null | grep -E '"(region|cpu_us|load|ms_per_s|total_ms_per_s|pct_of_one_core|under_budget|burn_in_error)"'
  ```

  `osd_load` per format: `"under_budget": true` with `"pct_of_one_core"` below 2 proves the
  budget for that format. `pct_of_one_core` is `total_ms_per_s` / 10: the `osd` and
  `perf-feed` threads' CPU over 60 s of the worst case (from their CPU clocks, as
  `pipeline.threads`) plus what the kernel threads used beyond a quiet
  minute without burn-in (`kernel_threads_extra`, which also catches unrelated noise, so it
  errs high). `--osd-load idle` gives the parked case. `rgn_bench` gives MI_RGN's own cost
  per format and region size: CPU µs per canvas update writing nothing, a 4K digit and the
  whole region, and how many buffers the canvas has. `run` logs the threads' share once a
  minute (`recorderd: burn-in CPU: osd … ms/s, perf-feed … ms/s: … % of one core`). A `perf`
  binary, if the image ever has one, could cross-check with the A7's PMU (`perf stat -t <tid>`
  on the `osd` thread); the figures above need nothing but `/proc`. To see I4's picture,
  record with `run --osd-format i4`.
- **`run --no-osd`** leaves MI_RGN out entirely (no `MI_RGN_Init`, no regions), whatever the
  burn-in settings: for bench runs in a boot where cardv ran and was stopped.
- **Never after a killed cardv in the same boot** (CAMERA-ISSUES R8): the first bench run with
  regions (run20) hit a kernel BUG in mi_rgn and the board reset. Burn-in is tested only in a
  boot where cardv never ran: a lab image built with `DTT_LAB_RECORDER=1` (os/README.md "Debug
  image: lab access"), which runs recorderd from `/mnt/mmc/dtt-lab/recorderd` in cardv's place.

### Cutover: what can go once recorderd replaces cardv

From the vendor tree (`/customer/.vendor`, built by `dtt-fwpack vendor`):

| Delete | Size (2.2.31ww) |
|---|---|
| `bootconfig/bin/cardv`, `apkkmsg`, `panel_probe.sh`, `riu_w` | 708 KB + small |
| ADAS: `libADAS_LINUX.so`, `libadas.so`, `libAPC_LINUX.so`, `libMD_LINUX.so`, `libaiengine.so`, `libmi_ipu.so` + `mi_ipu.ko`, `libmi_ive.so`, `libmi_vdf.so` (ADAS data `adas.dat`, `adas/` already left out) | about 1.7 MB |
| ffmpeg: `libavcodec`, `libavformat`, `libavutil`, `libswresample`, `libswscale` | about 1.8 MB |
| audio codecs: `libfdk-aac`, `libg711`, `libg726` | 451 KB |
| stamp: the seven `bootconfig/bin/70mai*.bmp` links, `/usr/sbin/dtt-watermark`, `/usr/share/dtt/watermark`, cardv's stamp font `bootconfig/bin/font/` (`HZ8/12/16.mz`, `ascii_24x24.mz`, `ascii_32x32.mz`) | 295 KB + ours |
| other cardv-only libraries: `libDCF.so`, `libIPC_msg.so`, `libexif`, `libfbc_decode.so`, `libcam_fs_wrapper.so`, `libmi_iqserver.so`, `libmi_shadow.so`, `libmi_mipitx.so`, `libsigma3a.so`, `libpcprofile.so`, `libstdc++`, `libm`, `librt`, `libresolv` | about 1.7 MB; confirm nothing else of ours links them |
| `bootconfig/iqfile/isp_api.xml` (IQ server description) | 137 KB |
| camweb's `watermark` setting (API.md §10.1) | replaced by the `burnin_*` settings |

| Keep | Why |
|---|---|
| `ld-2.30`, `libc`, `libpthread`, `libdl`, `libgcc_s` | recorderd and `libcam_os_wrapper` need them |
| `libcam_os_wrapper`, `libmi_common`, `libmi_sys`, `libmi_isp`, `libcus3a`, `libispalgo`, `libmi_sensor`, `libmi_vif`, `libmi_vpe`, `libmi_divp`, `libmi_venc`, `libmi_rgn`, `libmi_ai`, `libmi_disp` | `dl::LIBS` |
| `libmi_ao`, `libmi_panel`, `libmi_vdisp` | voice prompts and the screen (shell) |
| `libfuse` + `bin/lfs` | `/misc` |
| modules: `mhal`, `mi_common`, `mi_sys`, `mi_sensor`, `mi_vif`, `mi_vpe`, `mi_divp`, `mi_venc` (+ `venc_fw/chagall.bin`), `mi_rgn`, `mi_ai`, `mi_ao`, `mi_disp`, `mi_panel`, `mi_vdisp`, `fbdev_video`, `imx415_MIPI`, `tp9950_MIPI`, `comGsnr`, `ip6303_battery`, `adc-keys`, `apk_misc` | pipeline, screen, sensors, power, keys |
| `bootconfig/iqfile/imx415_api.bin` (+ `imx415_iqfile.bin` and its links), `mmap.ini`, `board.ini`, `model/Customer.ini` | IQ and MI memory layout |
| to check before removal | `mi_ldc.ko`/`libmi_ldc`, `mi_gyro.ko`/`libmi_gyro`: unused by recorderd, but `mmap.ini` may reserve memory for them |

### Audio

`recorderd run` captures the microphone through MI_AI (`hal/sigmastar/audio.rs`) with cardv's
own device attributes, read live: 16 kHz, 16 bit, mono, frames of 1024 samples. The structure
`MI_AI_GetFrame` fills is not measured yet: it is read from an oversized buffer and the layout
is picked by the first channel's length (2048 bytes) among divinus's Infinity6 layout and a
2-channel variant; neither matching stops audio (with a dump) and the video records on.
`hw-test` writes `mic.pcm` to check it. Bench, 19 Dec (run18): the device and channel start
but `MI_AI_GetFrame` returned no frame in 20 s: the output port had no user depth
(`usrDepth 0`, `TotalReadFrmCnt 0`). cardv's sequence (disassembly: `audioInOpen`,
`initAudioEncoder`) is `MI_AI_InitDev(NULL)`, `SetPubAttr`, `GetPubAttr`, `Enable`,
`MI_SYS_SetChnOutputPortDepth`, `EnableChn`, then optional resampling, VQE and
`SetVqeVolume`; recorderd now does the same up to `EnableChn` (depth 4 of 8). run21: the depth
took (`usrDepth 4`), the device still reads nothing (`TotalReadFrmCnt 0`). One difference left:
cardv runs with `LD_LIBRARY_PATH=/customer/.vendor/lib`, so libmi_ai loads its VQE library
(`libAPC_LINUX.so`: "_MI_AI_OpenVqeLib: success"); hw-test ran without it ("Can not load").
run22–run24: with that variable recorderd died at bring-up (`libispalgo.so`: undefined `log2`;
recorderd does not link libm and libispalgo does not list it), so `dl.rs` now puts `libm.so.6`
in the global scope first. Opening the voice library by path does not help: it has no SONAME,
so libmi_ai's bare-name `dlopen` finds only what the search path finds. recorderd therefore runs
with `LD_LIBRARY_PATH=/customer/.vendor/lib` like cardv (the lab service sets it). Also new:
`MI_AI_GetFrame` gets a NULL echo-cancellation frame (AEC is off; until run24 it got a buffer)
and each new error code is logged. Next run checks all three.
run29–run34: the mic still often delivers nothing (0xa004200d, no buffer), and in run34 it
started only when the video pipelines were restarted. cardv starts MI_AI after the sensors and
VIF and before any VPE, DIVP or VENC channel, so the backend now starts the microphone right
after MI_SYS, before the video (`BackendConfig::mic`), and logs the first frame's delay
(CAMERA-ISSUES R9).
Teardown runs only after a successful start: disabling a device that was never enabled
segfaults libmi_ai (run15/run16). The stock firmware encodes AAC with fdk-aac, whose licence is not MIT, Apache or BSD, so it
cannot be used. recorderd records PCM (`sowt`, 16 kHz mono, about 256 kbit/s) by default on the
hardware path; AAC support is in the muxer for when an encoder that meets the licence rule is
found (open question). ffmpeg plays `sowt` in MP4 (tested); playback in the app's player is to be checked.

## S7: encrypted recordings (prototype, feature `encryption`)

Design (`crypto.rs`), off by default and not optimised:

- A 256-bit recording key per camera, generated on the camera, stored in `/data` wrapped for
  each paired phone (sealed to the phone key at pairing, like the pairing bundle), never on the
  card. `key_id` = first 8 bytes of SHA-256 of the key.
- `.dtte` file: 32-byte header (`DTTE1`, random `file_id`, `key_id`), then one record per init
  segment and per `moof`+`mdat`: `len u32 | index u32 | ChaCha20-Poly1305(ciphertext + tag)`.
  Per-file key = HKDF-SHA256(recording key, salt `file_id`, info `dtt-clip-v1`); nonce = record
  index; AAD = header ‖ index. Records cannot be reordered, moved between files or altered.
- Power safety is the same: records are appended with the same fsync policy, a cut file opens to
  a prefix of whole records, which is a playable fMP4 prefix (tested).
- Incident hashes would cover the ciphertext records (what is on the card), so manifests verify
  without the key; the app decrypts for export.
- Contract impact if adopted: a `.dtte` extension in CONTRACTS, API.md §8 downloads of
  ciphertext plus a key-unwrap endpoint, camweb cannot make thumbnails or live view from files
  (live view is unaffected: it comes from the encoder), and the recovery pass learns the record
  framing.
- Cost to measure: ChaCha20 on a Cortex-A7 with NEON is plausible at 53 Mbit/s but unmeasured.

## Dependencies

All already in the workspace lockfile; versions checked as latest stable on crates.io
(18 Dec 2026): `serde` 1.0.230, `serde_json` 1.0.157 (MIT/Apache-2.0), `sha2` 0.11.3,
`hkdf` 0.13.0, `chacha20poly1305` 0.11.0 (MIT/Apache-2.0), `ed25519-dalek` 3.0.0
(BSD-3-Clause), `libc` 0.2.191 (MIT/Apache-2.0), `zeroize` 1.9.2 (MIT/Apache-2.0), and
`dtt-core` from this repository. Build-only, with feature `sigmastar` (checked 19 Dec 2026):
`ab_glyph` 0.2.33 (Apache-2.0), `tiny-skia` 0.12.0 (BSD-3-Clause), `svgtypes` 0.16.2
(MIT/Apache-2.0) and their dependencies (permissive), for the burn-in glyphs; none of them is
in the camera binary.

## Open questions

- The MC3413 runs at ±2 g (set by `comGsnr.ko`): each axis clips at 2 g, so impacts above that
  are under-read. Changing the range means writing the chip's configuration, which the driver
  owns.
- G-sensor thresholds and axes, the GPS log's columns 7–9 on the stock camera (API.md Q8), and
  the G-sensor's real sample rate: Phase 0 traces.
- FAT and fsync on this kernel's SD driver: whether `fdatasync` every 2 fragments holds the
  latency budget at 53 Mbit/s, and which I/O scheduler is in use (ioprio needs CFQ/BFQ).
- VENC headroom for a rear low-res stream (API.md Q7) and for 4K30 + rear + low-res + JPEG at
  once.
- An AAC encoder under MIT/Apache/BSD, or keep PCM.
- Key management for S7, if S7 is wanted.
- The rear VIF pipe assignment (see SigmaStar integration).
- Owner decisions: burn-in defaults (logo and date/time on, speed and coordinates off), the
  date default (`text`), the front ceiling (45 Mbit/s vs stock 30), and whether
  `burnin_speed_unit` should follow the shell's own unit setting instead of being separate.
