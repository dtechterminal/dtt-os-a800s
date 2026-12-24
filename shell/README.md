# shell: the camera display

The display UI of DTT OS for the 70mai A800S (PLAN §5, §7; Phase 3), in the owner's **Two dots**
design (Claude Design boards `Dots-*` and `Dots-Notes`, 19 Dec 2026): the driving screens, the
signals, the column menus, pairing (UI-12), paired phones, and alerts. Rust, one thread, a static
ARMv7 musl binary.

Status (19 Dec 2026): the screen UI of every DTT OS image (Phase 1: stock cardv recorder
underneath; the stock UI is gone, os/README.md "Screen UI"), with real data through
`stockbridge` (below) and powerd. Tested end to end
there with injected keys and screenshots: docs/CAMERA-ISSUES.md, "Display UI". Every screen also
renders in the simulator (screenshots below).

## Build and test

```sh
cargo test -p shell                       # 76 tests
cargo test -p stockbridge                 # Phase 1 feeds, one end to end over the sockets
cargo clippy -p shell --all-targets -- -D warnings
sh shell/build.sh                         # camera binary: shell/dist/shell (ARMv7, static, ~1.6 MB)
cargo run -p shell --bin shell-sim -- shell/sim/screens.script OUTDIR   # every screen as PNG
cargo run -p shell --bin shell-sim -- --dots-gallery OUTDIR             # the 19 boards' sample values
cargo run --release -p shell --no-default-features -- bench 600         # redraws and memory
```

On the camera: `shell run` (defaults below), `shell probe-keys` (prints evdev key codes while
the owner presses each button). Lab images: `shell stockbridge` (the Phase 1 feeds) and
`shell stockbridge query SOCKET COMMAND [SECONDS]` (prints a feed; the camera has no `nc`).

## What it shows: Two dots

One dot per camera sits in the clock in the top-left corner of every screen: filled red while
recording, filled amber while heat lowers the stream (powerd `fps_reduced`/`bitrate_reduced`), a
white ring when not recording (unplugged, no feed, a card fault). Top dot front, bottom dot rear.
The design system and every screen are pure functions in `src/dots.rs`; `src/shell/views.rs`
fills them with real values; `src/shell.rs` decides which one is up.

**The car decides how much it shows** (GPS speed sampled once a second):

| State | When | Screen (board) | Keys |
|---|---|---|---|
| Start check | once, after the boot screen, for 10 s or until a key or the car moves | `StartCheck`: READY, both cameras with resolution, CARD (% full, GB free), GPS (fix), PARKING (powerd guard) | any key continues |
| Moving | faster than 2 m/s (7.2 km/h) | the view chosen under Device › Screen › View (or `driving_view`): **Live** (`DriveLive`: video, band with clock and speed, rear frame), **Speed** (`DriveSpeed`), **Clock** (`Moving`, `MovingNight` 19:00–07:00), **Off** (panel off). Clock and Speed carry the note `REAR CAMERA NOT RECORDING`, `LOWERED FOR HEAT`… (the `Moving` board's rules). No key labels, unless the app's *Buttons while driving* is Shown (`driving_keys`, below) | every key saves the moment (`mark`), even with the panel off |
| Stopped | 3 s at or under 2 m/s, or no fix | `StoppedLive` (Live view: the picture stays, rear frame above the keys) or `Stopped` (trip: duration and saves, the trip tape with saved moments, card and heat) | Photo · Save · Mic · Menu; hold Photo: the rear camera (below) |
| Parked | powerd `power.parking` | `Parked`: trip, parking guard line; dark again 30 s after a key | – · – · Guard (powerd `parking.enabled`; turned off here, the camera switches off after 10 s) · Menu |

**Buttons while driving** (`driving_keys`, owner 20 Dec 2026: "the menu buttons should usually
hide when the car is moving; give this option in the app"). Hidden by default; set only from the
app (camweb forwards it over the shell socket, below), not in the camera's menus. Shown: the
driving views carry the Stopped screen's key row, and since every key saves the moment while
moving, all four read SAVE · this moment. Live view: the row on the see-through band as when
stopped, the rear picture above it (`video front+rear-high`, the Stopped position) and the
speed-camera badge above it on the left (y 284 to 380). Clock and Speed (on black, with the rule):
the clock or the speed moves up 24 pixels; Clock's note sits between the clock and the keys,
Speed's goes to the right of the band (the only room left); while a camera is ahead, its badge
takes the key row's place there as it takes the note's (the keys still save). Stopped, Start and
Parked do not change. Screens `54`, `55`, `56`, `56a`.

**The rear camera in one press** (asked after the car test of 20 Dec 2026: a direct way to
see the rear from the live screen). On the Stopped screen, holding PHOTO (0.8 s, the long press; a hold takes no
photo) shows the rear picture full screen (`video rear`): the band with the clock, the dots and
REAR, and FRONT under the first key; any key goes back to the front (and does nothing else).
PHOTO says `hold: rear` while the viewer can open; otherwise the hold leaves a note there for
3 s instead: `no rear signal` (stockbridge or recorderd says the rear is not `ok`; cardv's
`disp switch 1` would only restart the front), `not available yet` (the recorder answered
`unsupported`), `no live picture`, `off for heat` (powerd `live_off`). Stopped only: while
moving every key saves the moment as before (`driving_keys` changes only the labels), and the
viewer closes when the car moves (the chosen `driving_view` takes over, Off included), parks, or
loses the rear signal. From the trip board (View Speed, Clock or Off) the hold works too: the
video layer is on only while the viewer is. Two layout switches per look (`rear`, then back).
When S10's hold key is K1 (`forget_all_key`), the hold stays S10's. The inset in Live view stays
off (`REAR_INSET_CHECKED`) until the rear picture is checked in the car (V17).

recorderd shows the rear full screen when it runs with `--display-rear` (`display_rear=on` in
`/data/recorder`, recorderd/README.md "Rear full screen on the camera display"); a refusal of
`video rear` for a while (`unavailable`: the rear camera restarting, its preview failed), at the
viewer or at a supervisor poll, closes the viewer to the front with `no picture` and never
takes the front picture away. A recorder that cannot show the rear (recorderd without
`--display-rear` answers `video rear` with `unsupported`) does not cost the live picture: the shell goes
straight back to the front layout, says `not available yet` under PHOTO, and does not ask for
the rear again until the recorder changes; Aim drops its REAR key. Likewise an `unsupported`
inset layout (`front+rear`, `front+rear-high`) falls back to `front`, also when the refusal comes
at a supervisor poll (a switch boot asks for the picture shown again at each poll, every 3 s, so
a display stall is noticed, CAMERA-ISSUES R18). Only a refused front picture, or any refusal other
than `unsupported` (a stall answers `unavailable`), means "no picture for this boot" (opaque
views, `RECORDING · NO LIVE PICTURE`). Screen `12`.

**Events are banners; states take the whole screen.** SAVED (`Saved`, white, 2 s: a mark from a
key or the app, an impact from recorderd's `gsensor`, an event clip from stockbridge's
`clip_saved`) and HOT (`Heat`, amber, 4 s on each powerd heat step up: what was lowered and the
steps powerd took so far, screen dimmed · live view off · frame rate lowered) are an 88-pixel
strip under the band, over whatever screen shows: the live picture, the band, the keys and a
Performance run stay in view (the boards drew both as whole screens, which hid the road and a
run for seconds at a time: the owner's drive of 20 Dec 2026). A key clears a banner and does
what it does on the screen under it (moving, it saves again). NOT RECORDING (`NotRecording`,
hazard tape until a key: no card, card error, card full, card needs formatting, recording
stopped, recorder error; back for a new reason) and the shutdown hazards (`Overheat` TOO HOT
85°, POWER LOST, PARKING OVER, BATTERY LOW) still take the whole screen, with no banner over
them; any key leaves them and does nothing else. Screens `04`, `07`.

**Menus are columns, each the key under it** (`Menu`, `MenuCamera`, `Setting`): three choices
and a way back, values in large type, the setting in force white with `IN USE`.

| Menu | Columns |
|---|---|
| Menu | Camera (front, rear, clip, mic) · Phone (pair, Wi-Fi, phones on the hotspot) · Device (card, heat, GPS) · Close |
| Camera | Front (resolution → 1080p / 1600p / 2160p, camweb `setting VideoRes …`) · Rear (its resolution; nothing to choose, never off: D18) · More · Back |
| Camera › More | Clip (1 / 2 / 3 min, camweb `setting VideoClipTime …`) · Video (On the video) · Parking · Back |
| Camera › More › On the video | Logo (the DTT OS mark on the clips, camweb `watermark on/off`) · Speed (Off → Speed → Speed + place → Place: camweb `setting SpeedStamp …` and `setting GpsStamp …`) · Timing (recorder switch boots only: recorderd's performance card on the front video, `setting burnin_performance ON\|OFF`, applied at once; `–` in cardv boots) · Back. cardv reads the logo only when it starts, and nothing restarts it within a boot (R4); the stamps go to cardv as `MenuSet` like any camweb setting, but whether cardv redraws them before its next start is not verified, so after either change the band says AT NEXT START. No Time column: cardv has no switch for the date on the video |
| Parking | Guard · Start (delay) · More (Limit, Wire) · Back (powerd settings) |
| Phone | Pair · Wi-Fi (name, hotspot, password on request, sign in a browser) · More (Phones, Web sign-in, Hold) · Back |
| Device | Card (facts) · Screen (View, Sleep, Unit) · More (Power and heat · Timing · More: Aim, About, Language) · Back |
| Device › More › Timing | Performance mode (API.md §17): `src/perf.rs`, its own module in the Two dots fonts and palette (`perf::style`). Live speed with max, average and GPS rate (the speed, the running timer and the lap clock follow every live sample, below); test picker (three presets in the display unit first, one per key); the test screen (STOP / SLOW DOWN / SPEED UP / NO GPS / CALIBRATE in amber, READY in green, live speed in blue while timing with the timer in tenths, the result in tenths with its quality); lap timing (line, lap clock in tenths, delta to the reference, last and best); history (perfd `results`). Four state lights in the top bar: GPS quality, waiting, armed, timing (white after a result); errors and confirmations show in the top bar for 3 s. Keys: Live: Test · Laps · History (hold: reset max and average) · Back. Test: Arm/Cancel · Tests · – · Back (Back disarms). Laps: Set line · Start/Stop · – · Back |

**Speed camera ahead** (speedcamd's `speedcam` feed, speedcam/README.md): while it reports a
camera within 1 km, every driving view carries a badge, the camera icon and the distance (`350 M`,
`1 KM`) in black on hazard yellow, 96 pixels high: bottom left in Live view (clear of the rear
picture), centred at the bottom in Clock and Speed, where it takes the note's place until the
camera is passed. Stopped near a camera (a red light before it, a jam) it stays: bottom left above the tape band in Stopped Live view, top right beside THIS TRIP on the trip board. Not on a board; the smallest thing that reads at a glance. It does not turn
the panel on (View Off stays off: the voice speaks), and it goes with the alert, with alerts
turned off, or when the feed closes. Screens `04a`, `09a`, `50a`, `51a`, `53a`.
Too fast for that camera (`alert.over`) the badge turns red and shows its limit as a round sign, in
the display's unit (`04b`). With no camera ahead, speedcamd's rest reminder (`rest_min`) puts `TAKE A
BREAK` in the same place for a minute (`04c`). Both are drawn in `src/badges.rs`.

Pages share one layout (`Pair`): a large code, word or QR code, a line, quieter lines, keys.
Pairing shows the code first, as the board does (QR on K1); the approval prompt is ALLOW? with
the phone's name (sanitised per type style) and the check code, Deny · – · – · Allow; results
(PAIRED, NOT PAIRED, TIMED OUT, REMOVED, FORGOTTEN, NOT SAVED…) close after 4 s or on OK.
Aim (`Aim`) shows guide lines over the live picture with Front · Rear · – · Done.

Screenshots from the simulator (ARGB4444 over a drawn stand-in for the video layer), in
[`screens/`](screens/); the script produces all 58. Side by side with the boards: the gallery
(`--dots-gallery`, the boards' own sample values) matches them to anti-aliasing (mean
difference 0.3 to 2.0 levels of 255; Share differs by its QR code).

### Two dots: decisions taken here

- Ten colours, all three-digit hex (exact on ARGB4444); one typeface, Google Sans Flex (owner,
  19 Dec 2026, in place of the boards' Roboto Flex), pre-rendered per style at the boards' sizes,
  weights and widths (wght, wdth, opsz = px, letter spacing) at build time; advances and kerning
  from rustybuzz, `tnum` where the boards ask for tabular figures (not on spaces, as WebKit does),
  kerning pairs under 0.5 px left out (size); square corners; see-through bands are black at
  10/15 alpha. The matches above are against the boards rendered with Google Sans Flex.
- Camera › More holds Clip · Video · Parking: the microphone left it for On the video, and stays
  on the stopped screen's third key and in the menu's Camera summary.
- Performance is *Device › More › Timing*; Aim and About moved one level down
  (*Device › More › More*).
- Heat never pauses a camera: the board's `PAUSE REAR` step is not offered (D18). The camera's
  ladder is powerd's: screen dimmed, live view off, frame rate lowered.
- SAVED and HOT are banners under the band, not the boards' whole screens (above); the gallery
  draws them over Live view.
- While powerd's `live_off` is in force, Live view shows as the Clock view.
- The trip is the current recording (`recording.since`); a resolution change restarts it.
- The front resolutions are the A800S's real ones: 1080p, 1600p, 2160p (the board says 1440p).

### Hidden for now (no source yet)

Shown on the boards, left out on the camera until something measures it: trip distance and the
impact's g value; "loops after 9 h 40 m"; GPS satellites and "time synced" (the Phase 1 GPS log
has neither; satellites show when a feed sends them); parking guard "buffered", "cut-off 12.0 V"
and "GUARD ON IN 10 s"; the heat thresholds `HEAT STEPS FROM 70° · OFF AT 85°` (powerd does not
publish them); Review (no playback on the camera) and Share by QR (needs a guest mode in camweb,
UI-14 on the notes); Aim's tilt (`LEFT SIDE 2° LOW`); Phone "Home sync" and Device "Update
ready". In Phase 1 the rear frame is not drawn (stockbridge answers `video …` with
`unsupported`, cardv's own live view stays), and the Parking columns say the power service did
not answer.

## Map and compass

`navui.rs` (screens) and `mapview.rs` (the picture); design and costs in
[docs/NAVIGATION.md](../docs/NAVIGATION.md). The map is drawn by navd, an add-on (navd/README.md): the
shell looks for its program (`--navd-file`) when it polls the supervisor, and without it there is no map
screen and no hint for the key.

- Open: hold MENU on the stopped live view. BACK returns to the
  live view. While driving the screen stays and its key labels go, like the other pages.
- **Map**: VIEW switches to the compass; OUT and IN zoom (hold IN: follow the speed again; hold
  OUT: north up or car up). The picture is drawn by a low-priority thread from the packs in
  `--maps DIR` (default `/mnt/mmc/.dtt-maps`), at most once a second, and only while shown. It is
  opaque, so the video layer is off while it shows; recording goes on.
- **Guidance** shows over the map when a `nav` status section arrives: distance and manoeuvre,
  the road, what is left, and the route's line (from the follower's
  `/tmp/nav-follow/route.bin`). speedcamd sends that section (docs/NAVIGATION.md "Camera
  processes"); its state `lost` shows as "MAP NOT READABLE".
- **Compass**: the GPS course in degrees and words with the speed. Under 1.5 m/s the last
  heading is held and the screen says so; the camera has no magnetometer.
- Simulator: `shell-sim shell/sim/nav.script OUT --maps DIR` and
  `shell-sim shell/sim/guide.script OUT --maps town` (the made-up town with a route).
- Texts: `i18n/navigation.txt`, in all eight languages; the tests run both scripts in each.
  Names on the map are the map's own: a name the language's letters cannot write shows in
  Latin letters or as the road's number. The letters on the compass tape stay N E S W in Hindi
  and Persian.

## How PLAN §7 is met

1. **Video stays on the video layer.** The overlay is transparent where video shows; the shell
   asks recorderd for the layout (`video front+rear`, `front+rear-high`, `front`, `rear`, `off`;
   `sleep` while the panel is off, so recorderd feeds the display 5 frames a second instead of 30)
   and draws the frame round the rear window only after recorderd said `ok`. Speed, Clock, menus
   and signals are opaque and switch the video layer off.
2. **Redraw only on change; clock and speed once a second; static dots.** Screens are lists of
   widgets; the compositor redraws only widgets that changed (multiset diff, damage rectangles
   merged) and sends only those rectangles to the frame buffer. Speed and the recording time are
   sampled once a second, however often GPS updates arrive. One exception (owner, 20 Dec 2026:
   real-time speed on the Performance screen): on Device › More › Timing's Live, Test and Laps
   views the speed, the running test (timer, distance) and the lap (clock, delta) follow every
   perfd live sample (`perf::Model::on_sample`), at the GNSS rate, and only their widgets are
   redrawn; maximum, average and the GPS rate stay once a second. Simulator
   (`performance_speed_follows_every_sample`): 10 samples a second give 10 frames a second of
   about 20 000 pixels each (Live; 48 000 on Test, whose timer line is a full-width row), 4–5 %
   and 10 % of the screen; the same samples on the home screen give no frame.
3. **No gradients or blur; no full-screen transparency over video.** The drawing code has no
   gradient or blur. Over video only the top band and the key row are see-through (one black at
   10/15); the hazard tape is flat stripes.
4. **Glyphs and icons pre-rendered at build time; tiny-skia only for the boot screen.** `build.rs`
   renders 30 Google Sans Flex styles (only the characters each needs), Roboto for the boot screen and
   MISC pictures, and eleven Material Symbols into run-length coded 4-bit coverage (593 KB in the
   binary, 232 KB gzipped). Glyph coverage comes from the varied outline's own box
   (`raster_glyph`; ab_glyph's default-instance box let narrow instances spill into the next
   row). Two dots uses only the built-in blitter; tiny-skia draws the boot
   screen's rounded shapes, which is redrawn whole.
5. **ARGB4444.** Default format; `--format argb8888|argb1555` switch. 4444 keeps 16 alpha levels
   for text edges and the palette survives (dark grey `#121318` becomes `#111111`, losing its blue
   tint). 1555 loses anti-aliasing.
6. **No animation.** Every change is instant.
7. **Screen off after a timeout.** *Device › Screen › Sleep* (never, 30 s, 1, 3, 10 min); off
   while moving in the Off view; off when parked (30 s after a key press); the power key toggles
   it. The first press on a dark screen only wakes it, except while moving, where it saves the
   moment. Signals, pairing, approvals, shutdowns and a new reason for NOT RECORDING wake it.
   NOT RECORDING and TEST RUNNING keep it on, but obey the power key (which closes NOT RECORDING
   as any other key does, so moving, the next key saves the moment), and a parked camera with a
   card fault goes dark after the 30 s too. Performance is exempt while it is
   busy (a test waiting, armed or timing, a lap session open, or a result for 60 s): the car
   moving does not close its screens (it closes every other menu), so neither the timer nor the
   Off view blanks a run. Once it is not busy and the car still moves, its screens close (a test
   still set up is cancelled, as Back does) and the driving view and its timer take over.

## Interfaces

Everything outside the process is behind two traits, `Display` (frame buffer) and `Ctl`
(commands), plus the status feeds; the simulator implements them in memory.

| What | Path | Direction | Contract |
|---|---|---|---|
| Frame buffer | `/dev/fb0` | write | 896×512, two pages by panning (`FBIOPAN_DISPLAY`), `FBIOBLANK` for screen off |
| Keys | `/dev/input/eventN` named `adc-keys` (camera: `soc:adc-keys`, `event0`) | read | `EV_KEY` press/release; repeats ignored; key map in settings (defaults from the camera: 139, 103, 108, 28 left to right, 116 power). Power: a press turns the screen off or on; held 3 s it sends powerd `shutdown` (the camera switches off; the stock UI did that on a press). A hold is timed by the kernel's event times (`EVIOCSCLOCKID`, monotonic), not by when the loop read them: the loop may have waited for a service's reply. If the driver refuses that clock, by the loop's time |
| Zone file | `/data/camweb/utc_offset_s` (`zone_file`) | read (at start, then every 2 s) | Seconds east of UTC (CONTRACTS "Camera clock"). The system clock holds UTC; the clock in the corner of every screen, the date, night hours and trip times are UTC plus this, from boot and without a phone. No file: UTC |
| camweb display file | `/tmp/camweb-display.json` | read (checked every 250 ms) | `pairing.state`, `qr`, `code`, `code_expires_in_s`, `attempts_left`, `ssid_suffix`, `approval {state, client_name, check_code}`, `web_login`, `ssid`, `uptime_ms` |
| camweb control | `/tmp/camweb.ctl` (the image runs camweb with `/run/dtt/camweb.ctl`: `--camweb-ctl`) | commands | `pair-open` (its reply's `ssid` and `passphrase` feed the code view), `pair-close`, `pair-approve`, `pair-deny`, `login-open`, `login-close`, `clients`, `revoke <kid>`, `forget-all` → `{"ok":true,"revoked":n,"rotated":b}` (`rotated`: netd changed the Wi-Fi password; waits up to 12 s, since camweb asks netd first), `settings` and `setting <id> <value>` (front resolution, clip length), `wifi-details` → `{"ok":true,"ssid":…,"passphrase":…}` (on an error, the netd feed's) |
| powerd | `/tmp/powerd.sock` | `subscribe`; `settings`, `set <id> <json>` | `thermal` and `power` sections and events (powerd/README.md). Phase 1: stockbridge |
| recorderd (**proposed**) | `/tmp/recorderd.sock` | `subscribe`; `photo`, `mark`, `mic on\|off`, `video front+rear\|front+rear-high\|front\|rear\|off\|sleep` | `recording`, `cameras`, `sd`, `gps` sections; `gsensor`, `moment_marked`, `clip_saved` events. recorderd's reply to `mark` names the moment (`moment_id`), so its `moment_marked` 30 s later and the `clip_saved` of its clips are not shown as another save; stockbridge gives no id, and a `moment_marked` within 10 s of a key is that key's. Phase 1: stockbridge |
| netd (**proposed**) | `/tmp/netd.sock` | `subscribe`; `wifi-details` | `wifi` section, with the additive `hotspot` {`ssid`, `state`} and `home.ip`. Phase 1: stockbridge |
| perfd | `/tmp/perfd.sock` (`--perfd`) | `subscribe live` (reconnects quietly every 2 s while perfd is stopped: it runs on demand); `hold shell 30` every 10 s while a Performance screen shows, `release shell` when it closes (the hold is what keeps an on-demand perfd running; it exits 120 s after the last one); when the hold finds no perfd, the supervisor's `{"op":"start","name":"perfd"}` (at most every 10 s) and the hold again every second until it answers; `arm`, `cancel`, `line set`, `lap start\|stop`, `speed reset`, `results 8` | `performance` section, `sample` lines (speed, timer and lap drawn at once on the Live, Test and Laps views; the rest once a second), `performance_result` events (CONTRACTS "perfd socket") |
| speedcamd | `/tmp/speedcam.sock` (`--speedcam`) | `subscribe` | `speedcam` section {`enabled`, `cameras`, `voice`, `gps`, `alert` {`distance_m`, `type`, `limit_kmh`, `over`} or null, `rest_min`} (CONTRACTS "Speed cameras") |
| Settings | `/data/shell.json` | read/write (atomic) | below |
| Language pack | `/data/camweb/language.dttlang` (`--language-pack`) | read (at start, and when camweb says so) | "Languages"; CONTRACTS "Language packs" |
| Shell socket | `/tmp/shell.sock` (`--socket`; the image: `/run/dtt/shell.sock`, mode 0660, group `dtt-ctl`) | serves | `settings` → `{"ok":true,"values":{"driving_view","driving_keys","language"}}`, `setting <id> <value>` → `{"ok":true}` or `{"ok":false,"error":"unknown_setting"\|"invalid_value"\|"no_language_pack"\|"internal"}`, saved and on the screen at once (`src/shell/remote.rs`); `language-pack` and `language-pack reload` ("Languages", CONTRACTS "Language packs"). camweb forwards the app's *Camera screen* settings here, so this file keeps one writer. Polled with the keys and feeds; a client has 200 ms to send its line |

**Leaving the screen.** `shell run` clears the overlay (zeros over `/dev/fb0`, both pages: cardv's live view alone) on every way out: an error return, a panic (hook), SIGABRT, SIGSEGV, SIGBUS, SIGILL, SIGFPE (in the handler, then the default action) and SIGTERM, SIGINT or SIGHUP (the loop stops, then the process ends by that signal as before). Only SIGKILL leaves the last frame; the next start draws over it. So `dtt-ui` `exec`s the shell (os/README.md "Fail-safe"). Tests: `tests/overlay_exit.rs`.

Status feeds use the local service protocol in CONTRACTS.md: `subscribe`, then
`{"type":"snapshot"|"state","data":{<API §5.2 sections>}}` and `{"type":"event","data":{…}}`
lines. When a feed closes, its sections are forgotten, so the screen never shows a stale red dot:
with no recorder feed both dots are rings. A value a feed leaves out is left off the screen,
never shown as a default (`audio`, `parking` and `satellites` are optional for that).

## Phase 1 data path (decision, 19 Dec 2026)

In Phase 1 the camera has no recorderd, powerd or netd feed: the stock `cardv` records, and the
facts live in its files, the IP6303 driver's sysfs and netd's own socket. **Decision: a separate
adapter, `stockbridge` (stockbridge/README.md), serves the documented local feeds from those
sources; shell has no Phase 1 special cases.** When recorderd and powerd arrive they bind the same
sockets and stockbridge goes away, with no change to shell. Considered and rejected: reading the
stock files inside shell (Phase 1 code in the UI forever, and every other client would need it
again); running the real powerd now (its parking and power-loss shutdown policy would fight
cardv's, which still governs in Phase 1).

| Feed | Section | Phase 1 source (checked on the camera) |
|---|---|---|
| recorderd | `recording` | `/tmp/rec_status` (`0`, `1`, `2` = event lock; NUL after it), `since` = its mtime when recording starts (kept through locks; moved with the clock when a phone sets a clock that was off); `audio` from nvconf `Camera.Menu.ApkGetMic`; `mode` from `Camera.Menu.Timelapse` |
| recorderd | `cameras` | front `ok` while cardv records, `Camera.Menu.VideoRes`/`EnCodingFormat`; rear `ok` while cardv records and writes rear clips (one of the two newest front clip sets in `Normal`/`Event` has its `B` twin: the car test of 20 Dec 2026 showed a ring while cardv wrote real rear clips, because nvconf `RearCamStatus` kept the store's default `DISCONNECT`), else from `RearCamStatus` (`DISCONNECT` → `absent`: the rear dot is a ring, "Rear not connected"). Never set by us (D18) |
| recorderd | `sd` | `/mnt/mmc` in `/proc/mounts`, statvfs; not mounted: IP6303 `SDINSERT` tells `error` from `missing` |
| recorderd | `gps` | last line of the newest `GPSData*.txt` (heading 1/100°, speed cm/s; flushed every ~4 s, so speed lags that much). `A` → `fix: 2d` (the log has no fix type or satellites) |
| powerd | `power` | IP6303 `DC`, `ACC`, `VBAT`, `CHG`; `pct` = the battery driver's `capacity`. No `parking` (cardv does not say) |
| powerd | `thermal` | IP6303 `NTC` and `TEMP_R` (`Temperature 81`) through powerd's own `heat` logic; `actions` empty because nothing acts on heat in Phase 1 |
| netd | `wifi` | netd `status` every 5 s; station count from `iw` while the hotspot is up |
| commands | | `photo` → FIFO `capture`; `mark` → `lock 1` (cardv locks the current clip for 30 s; not recorderd's 30 s before/after); `mic on/off` → nvconf + `audiorec 0/1`; `video …` → `unsupported` (cardv owns the video layer, so no rear frame is drawn); powerd `settings`/`set` → `unsupported` (the Parking columns say the power service did not answer) |

Packaging: the lab slot must stay under the stock bootcmd read (0x780000; 712 KiB headroom before
shell). shell alone is 574 KiB gzipped; a second binary with its own std and serde_json did not
fit, so stockbridge is linked into the shell binary behind the feature `stockbridge` (+85 KiB)
and runs as its own process and supervisor service (`shell stockbridge`).

Settings (`/data/shell.json`): `driving_view` (`live`/`speed`/`clock`/`off`; files with the old
`full`/`minimal` read as `live`/`speed`; also from the app), `driving_keys` (`hidden`/`shown`,
from the app only; files without it read as `hidden`), `language` ("Languages"; also from
the app; `en` by default and for a value this version does not know), `screen_off_s`, `speed_unit`
(`kmh`/`mph`), `forget_all_hold` (S10, **false**), `forget_all_key` (`k3`), `keymap`
(`[[code, "k1"], …]`), `backlight` (path of a `brightness` file for `screen_dim`, none by default).

## Languages

The firmware has English. Hindi, Spanish, Brazilian Portuguese, Russian, Turkish, Polish and
Persian are packs that the app carries; it sends the one the owner picks there (API.md §10.8) and
then changes the setting `language`. The camera keeps one pack: *Device › More › More › Language*
goes between English and that one, or says that the others are in the app. A change applies at
once. Without a good pack the screen is in English, whatever the setting says. The boot screen, the
watermark and the MISC pictures stay as they are.

**In code** the English text is the key (`src/i18n.rs`):

```rust
use crate::i18n::{places, tr, trf, trn, tx};
tr("PHOTO")                                      // &'static str
trf("Card {0}%", &[&62])                         // values
trn(n, "{0} try left", "{0} tries left", &[])    // plurals; {0} is n
const WHY: &str = tx("no picture");              // marks a text that tr() gets later
tr("STOP@lap")                                   // one English word, two translations: only STOP shows
let (font, text) = dots::fitted(places::LINE.fonts, tr("Card"), room); // or dots::run_in
```

**A new text** goes into `i18n/*.txt` (a new screen may bring its own file; all are read), with the
places it shows at and an example of its widest values, then the seven translations:

```text
== Card {0}%
@ line 100
hi …
es …
```

A place (`i18n/places.txt`) is a width in pixels, a number of lines and the text styles to try
there, the wanted one first: a translation that does not fit takes the next, smaller one. A text not
in the files shows in English, and `cargo test -p shell` fails on it. The tests check that every
text has every language, the same values and the right plural forms, that it fits its places, and
that every screen of both simulator scripts, in every language, has all its characters, shortens
nothing and lays no text over another. The simulator and the tests have all languages built in.

**After any change of a text, a place or a text style** make the packs again and commit them:
`cargo run -p shell --bin shell-sim --features sim -- --language-packs shell/packs` (a test fails
while their texts are old). The app's build copies them from there.

See a language with
`shell-sim SCRIPT OUTDIR --settings '{"language":"ru"}'`; a few are in [`screens/languages/`](screens/languages/).

**Characters.** build.rs renders for each style just the characters its texts need
(`build_i18n.rs`). The firmware has those of the English texts and the letters `places.txt` and the
styles ask for; a pack has all the others of its language, with the accented Latin letters and, for
Russian, the Russian alphabet in the styles that show names. A letter that neither has shows as `?`
in a value (a phone's name); a text with one stays English. So a value
that is not an example's kind (letters where the example has digits) needs its own place line.
Hindi and Persian are shaped at build time, each syllable or letter form as one glyph under a
private-use character; the camera draws them like any other character. Persian lines are put in drawing order as they
are drawn (`i18n::visual`) and sit at the right edge of their place; the keys and columns keep
their places, because the keys under them do. Digits are Latin in every language, and speed and
size units stay km/h and GB except in Russian.

**Packs** (`src/pack.rs`, format in CONTRACTS "Language packs"). A pack is a file from outside read
by a process that runs as root: every size has a limit, every glyph's data is checked before the
pack is used, and a file that fails anywhere is not used at all (tests with cut, changed and
hostile files). Its texts are found by a hash of their English, so a pack made for another version
of the firmware still serves the texts both have; one whose place changed stays English, as its
fit is not known. Its glyphs only fit the text styles it was made for: a change of a style
(`styles` in the header) makes the older packs useless, and the app must bring new ones. `i18n::set` drops
the glyphs in use and inflates the new ones to the heap. The texts of a pack stay there until the
shell restarts, because `tr` gives out `&'static str`: 15 to 35 KB for each pack used since, at
most 32 packs. A message on the screen closes when the language changes.

**Costs** (24 Dec 2026, the camera's release `dtt` binary): with the languages built in 5,564,684
bytes, now 5,043,716; gzip -9 3,143,860 and 2,651,877. The app carries 624 KB of packs. The
heap of the one language in use (`shell bench 600 --settings FILE --language-pack PACK`, on the host):

| | en | hi | es | pt | ru | tr | pl | fa |
|---|---|---|---|---|---|---|---|---|
| Pack, KB | | 186 | 37 | 39 | 110 | 50 | 54 | 148 |
| Heap in use, KiB | 0 | 518 | 88 | 92 | 280 | 112 | 118 | 320 |
| While it is inflated, KiB | 0 | 816 | 193 | 199 | 488 | 233 | 246 | 580 |

The time to inflate one on the camera is not measured; it happens at the start and at a change only.

## S10: hold to forget all

The gesture is implemented and **off by default** (`forget_all_hold: false`; *Phone › More ›
Hold*). When on, holding `forget_all_key` on the home screen shows a countdown page ("Keep
holding to forget all phones.") from the third second and sends `forget-all` at 10 s; releasing earlier does
nothing (and does not toggle the microphone). Which physical button S10 calls "the Wi-Fi button"
is not known: the A800S has four keys under the screen and a power key. `k3` is a placeholder.

*Forget all*, by the hold or by *Phone › More › Phones › All*, also changes the Wi-Fi password (netd
does it, camweb asks). The answer page says "The Wi-Fi password changed." only when camweb says
`"rotated":true`, else "The Wi-Fi password did not change." and to do it again, which works with no
phone left in the list too. The page that asks promises the change only while netd's `wifi`
section is there. While camweb works (seconds, when netd is busy) the screen says "Please wait", and
keys pressed before the answer page shows are ignored, so they cannot close it unread (by the
kernel's event times; a driver that refuses that clock gives none). *Show* on the Wi-Fi page asks for the password each time.

## Phase 0 items

| Item | Assumed | Probe |
|---|---|---|
| Key codes of the 4 keys and power | **Confirmed** (camera, 19 Dec 2026): 139, 103, 108, 28 left to right; 116 power (docs/CAMERA-ISSUES.md U3) | `shell probe-keys` |
| `FBIOPUT_VSCREENINFO` accepts 4444 and a 1024-line virtual height | **Works** on the camera (screenshots read ARGB4444 from the panned page) | `shell run` log, or `fbset` |
| Overlay alpha | straight (not premultiplied) per-pixel alpha | look at the screen |
| Panel off | `FBIOBLANK` | look at the screen |
| Backlight for `screen_dim` | unknown | `ls /sys/class/backlight /sys/class/pwm` |
| Input device name | **`soc:adc-keys`** (`event0`), matched by `input_name_matches` | `cat /proc/bus/input/devices` |

## Measurements (simulation, 18 Dec 2026)

`shell bench 600`: a 10-minute drive with GPS at 5 Hz, recording, a heat-step change every
5 minutes and a menu visit every minute, ARGB4444:

| | Result |
|---|---|
| Frames | 635 in 600 s (1.06/s), 21 full-screen (menus, wake), 5 430 compositions with nothing to draw |
| Pixels per frame | 29 850 average (6.5% of the screen, menus included) |
| Peak heap | 2 708 KiB: scene buffer 1 792 KiB + simulated frame buffer 896 KiB (device memory on the camera) |
| Peak RSS, macOS arm64 release | 5.3 to 5.5 MiB (three runs; dyld and libSystem included) |
| Peak RSS, ARMv7 static binary under QEMU user mode (Docker `linux/arm/v7`) | 10.3 MiB, which includes QEMU itself: a static busybox `grep` reads 8.0 MiB there |
| CPU | 0.32 ms per frame native (M-series), 11.2 ms under QEMU; not a camera number |

Budget: 8 MB (PLAN §7). Expected on the camera: heap about 1.8 MiB plus the touched part of a
1.6 MB binary. To measure on the camera in Phase 3.

## Assets and licences

- `assets/fonts/GoogleSansFlex-dtt.ttf`: Google Sans Flex 5.000 (the phone app's
  `app/phone/src/main/res/font/google_sans_flex.ttf`, from Google Fonts), OFL-1.1
  (`assets/fonts/OFL-GoogleSansFlex.txt`), the camera's typeface; opsz, wdth and wght stay
  variable. Subset with fontTools 4.69.1 `Subsetter`: U+0020-007E, U+00A0-00FF,
  U+2013/2014/2018/2019/201C/201D/2022/2026/2039/203A/2212 and the Polish and Turkish letters,
  `kern` and `tnum` kept, no hinting.
- `assets/fonts/RobotoFlex-cyrillic.ttf` (Roboto Flex 3.200, Russian), `NotoSansDevanagari-dtt.ttf`
  (Noto Sans Devanagari 2.007, Hindi) and `Vazirmatn-dtt.ttf` (Vazirmatn 33.003, Persian): from
  `google/fonts` at commit `ba5b6e57f9ba58c967fbe54dafb5eaa12fcc77c9` (24 Dec 2026), all OFL-1.1
  without reserved font names (`assets/fonts/OFL-{RobotoFlex,NotoSansDevanagari,Vazirmatn}.txt`).
  Subset with fontTools 4.69.1 by `assets/fonts/subset.py`, which also makes the Google Sans Flex
  one. Only build.rs reads the font files; the camera gets the bitmaps.
- `assets/fonts/Roboto-{Medium,Bold}-subset.ttf` (boot screen and MISC pictures): Roboto 2.138 (`googlefonts/roboto` release
  v2.138, `roboto-unhinted.zip`), Apache-2.0 (`assets/fonts/LICENSE`). Subset with fontTools 4.69.1:
  `pyftsubset Roboto-X.ttf --unicodes="U+0020-007E,U+00A0-00FF,U+2013,U+2014,U+2018,U+2019,U+201C,U+201D,U+2022,U+2026,U+2212" --layout-features=kern --no-hinting --desubroutinize`.
- `assets/icons/*.svg` (boot screen, MISC pictures, the speed-camera badge: `speed_camera`, filled, at 64 px only): Material Symbols Rounded 24 px (`google/material-design-icons`,
  `symbols/web/<name>/materialsymbolsrounded/`), Apache-2.0 (`assets/icons/LICENSE`).
- `assets/fonts/GoogleSans-{Bold,Regular}-dtt.ttf`: Google Sans 14.000 (the M3 tree's
  `dtt-os/assets/fonts/GoogleSans.ttf`), OFL-1.1 (`assets/fonts/OFL-GoogleSans.txt`). Only the
  boot screen's "DTT OS" uses it. Made with fontTools 4.68.0: `instancer` at wght 700 / 400,
  opsz 18, GRAD 0, then `Subsetter` with the text `DTOS `, `kern` kept, no hinting.
- `assets/logo/dtt-logo-paths.json`: the DTT mark v3 (owner approved 2026-12-11), copied
  unchanged from the M3 tree (`dtt-os/assets/logo/`). `build.rs` rasterises it at 192 px
  (ring even-odd, letters clipped by the clip circle).
- Crates (versions checked on crates.io 18 Dec 2026): `tiny-skia` 0.12.0 (BSD-3-Clause; no PNG
  feature), `qrcodegen` 1.8.0 (MIT), `serde` 1.0.230 and `serde_json` 1.0.157, `libc` 0.2.191,
  `png` 0.18.1 (simulator only), `flate2` 1.1.11 with miniz_oxide (the packs; at build time too); build time: `ab_glyph` 0.2.33 (Apache-2.0), `svgtypes` 0.16.2,
  `rustybuzz` 0.20.1 (MIT; advances and kerning of the Google Sans Flex instances),
  `ab_glyph_rasterizer` 0.1.10 (Apache-2.0; glyph coverage), checked 19 Dec 2026.
- No 70mai UI assets, fonts or sounds.

## Layout

`src/gfx.rs` scene buffer, fills, rounded rectangles, pixel formats · `src/text.rs` text from the
pre-rendered glyphs · `src/widget.rs` widgets and the damage-tracking compositor ·
`src/dots.rs` the Two dots design system and screens · `src/screens.rs` boot screen and MISC
pictures · `src/shell.rs` navigation, keys, redraw policy, traits · `src/shell/views.rs` state to
screens · `src/gallery.rs` the boards with their sample values (simulator only) ·
`src/input.rs` short/long/hold gestures · `src/model.rs` status sections, display file, settings · `src/shell/remote.rs` the shell socket's commands ·
`src/i18n.rs` the user's language, `i18n/` its texts ·
`src/device.rs` frame buffer, evdev, sockets, main loop · `src/sim.rs` fakes, script runner,
bench · `src/png_out.rs` simulator PNGs and the U-Boot logo · `src/jpeg.rs` baseline JPEG
encoder for that logo (simulator only, T.81 Annex K tables) · `src/perf.rs` Performance screens
(model, views, keys, layouts; `perf::style` is their only font and colour table) ·
`sim/screens.script` every screen · `sim/performance.script` the Performance screens
(`cargo run -p shell --bin shell-sim -- shell/sim/performance.script OUTDIR`; seven in
[`screens/`](screens/) as `perf-*.png`, `perf-13`/`perf-14` a run while driving with the Off
view).

Simulator script lines: `at <ms> key k1|k2|k3|k4|power [hold_ms]`, `at <ms> status <json>`,
`at <ms> event <json>`, `at <ms> sample <json>` (a perfd live sample), `at <ms> phone-pair <name> <check>`, `at <ms> phone-fail`,
`at <ms> down|up camweb|recorderd|powerd|perfd`, `at <ms> boot`, `at <ms> boot picture`, `at <ms> snap <name>`,
`at <ms> shell-ctl <line>` (a line on the shell socket, as camweb sends it: `setting driving_keys shown`). The fake camweb behaves like the
display-file contract (countdown, new code after a failure, `closing` after approval).

## Boot screen

The camera binary starts on the DTT OS boot screen (`screens::boot`), the M3's boot frame
(`dtt-os/bootlogo/CONTRACTS.md` "Frame geometry") scaled by 32/15 to the panel: the mark,
"DTT OS", eight step icons over a progress line, and what is starting. Bootloader, kernel and
system are done when the shell runs; the memory card, camera, recording and Wi-Fi steps follow
the status feeds; then "Ready". It gives way to the start check 1 s after ready (at least
2.5 s after start), stops waiting for Wi-Fi after 12 s, gives up after 30 s, and any key skips
it (the key does nothing else). Approval and shutdown overlays still take precedence.

**The owner's start picture** (`src/startpic.rs`, CONTRACTS "Start picture") takes the boot
screen's place when `/data/camweb/start-picture.bin` is a good one: same time on screen, same
keys, no steps. When the start takes over 8 s a pill at the bottom says what it waits for. The
file is read and checked once (688 KB, before the first frame; the time counts as part of the
boot screen's), drawn once, and its memory is freed with the boot screen. The shell starts only
when recording runs, so a picture cannot delay it; the bootloader's logo still comes first.

The power-on logo U-Boot shows from MISC is the same screen at its first step
(`screens::boot_logo`), so the shell continues it: `shell-sim --uboot-logo OUT.jpg` writes it as
the 480×854 baseline JPEG U-Boot takes (`os/board/a800s/misc/boot0_480x854.jpg`, see there).
`shell-sim --misc-pictures DIR` writes it and U-Boot's six update pictures
(`screens::MiscPicture`: updating, update done, update failed, install the update?, connect the
car charger, battery low) in the same colours, under their MISC file names.

## Test running and switch boots

The camera binary reads the supervisor's `status` every 3 s (`--supervisor`, default
`/run/dtt/supervisor.sock`) and `/proc/uptime`:

- **cardv stopped for a test** (`dtt-supervisor ctl stop cardv [REASON]`, so `cardv` has a
  `stop_request`): a full-screen hazard card, "TEST RUNNING", "Recording paused", the reason
  and how long ago, and "Camera up N min · it is not stuck". It stays until cardv runs again;
  keys do nothing but the power key. Why: the live view is see-through, and with cardv's
  display gone the panel showed the stale power-on logo ("Starting bootloader") through it,
  which the owner took for a hang three times (docs/CAMERA-ISSUES.md U18).
- **Recorder switch boot** (the supervisor runs `recorderd` and no `cardv`): nothing drives
  the video layer yet (G2), so Live view shows as the Clock view and the Stopped view stays
  opaque, both with "RECORDING · NO LIVE PICTURE" while recording. `dtt-ui` skips cardv's
  `/tmp/cardv_rec` wait and `disp start` in such a boot and waits for recorderd's socket.

Not yet shown on the camera: whether the panel shows fb0 at all once cardv's display has gone
(U13 needed cardv's `disp start` before fb0 showed), so both may need a display step of their
own (G2's MI_DISP work) before they are seen.

## Limitations

- Names of phones and networks show Latin-1, Polish, Turkish and Russian letters. Anything else
  shows as `?`, Hindi and Persian letters too: those need shaping, which only build.rs does
  ("Languages").
- Error details from other services (the last line of a FAILED page) stay English.
- The QR payload in the simulator is illustrative; camweb defines the real one.
- `wifi-details`: when neither camweb nor the netd feed answers, the passphrase shows "Not available".
- recorderd and netd sockets are proposals; in Phase 1 stockbridge serves them, otherwise both
  dots are rings.
- Bitrate and codec are not editable here (the app has them).
