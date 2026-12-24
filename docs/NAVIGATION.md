# Navigation: offline map, turn-by-turn, compass

An offline map, turn-by-turn guidance with voice and a compass on the camera's own screen, for
any country with OpenStreetMap data. This page is the design and its reasons; the numbers behind
each choice are in "Measured" at the end and are filled in as each stage lands. Status of the
stages is in the last section.

## Facts the design rests on

| Fact | Source |
|---|---|
| Screen 896×512, drawn in software into an RGBA scene, sent as ARGB4444; one thread; redraw only on change | shell/README.md "How PLAN §7 is met" |
| 2 × Cortex-A7, 800 MHz; Linux sees 118.9 MiB, 75 MiB available while recording; our services share 15 % CPU | docs/BOOT-TIERS.md, docs/research/toolchain.md §2 |
| Flash: one UBIFS with 6.2 MiB free. No map fits there | os/README.md |
| Stock cardv unmounts the card when files it did not record exceed 524,288,000 bytes; a normal boot already carries 180–250 MB of them (GPS logs, thumbnails, our logs) | docs/CAMERA-ISSUES.md R16, S13 |
| A second writer on the card costs the recorder frames | docs/CAMERA-ISSUES.md R22 |
| GPS: NMEA from the mux `/tmp/gps.sock`, 2 Hz with cardv, 10 Hz only while a client leases it. Heading is GPS course only: the camera has an accelerometer, no magnetometer | perf/README.md, speedcam/README.md |
| The `gps` status section carries `heading_deg`, and in cardv boots lags about 4 s | stockbridge/src/sources.rs, shell/README.md |
| Phone to camera over the camera's Wi-Fi: about 9 MB/s | owner's measurements |
| The camera's fonts are pre-rendered at build time for the characters each style needs | shell/build.rs |

## Optional

**An add-on** (owner, 24 Dec 2026). The map renderer, the follower's engine and the pack checks
are not in the firmware: they are one program, `navd`, that the app installs on wish and removes
(navd/README.md). Without it there is no map screen, and camweb takes no map and no route (409
`addon_missing`). The compass is in the firmware.

Route guidance is the owner's choice (24 Dec 2026): the camera setting `route_guidance`, off by
default. Off, camweb refuses a route (409 `guidance_off`) and drops the one being driven, so the
follower never starts: no thread, no pack open, no GPS lease, no speech; one `stat` of the route
file every 5 s is all that is left. The app has no Navigation tile then. The compass, and with the
add-on the map screen and sending maps, work either way.

## Who does what

One Rust crate, **`nav/`**, with no dependencies: the pack format and reader, the map renderer,
map matching, the router, guidance, search. On the camera only
`navd` links the reader, the renderer and the router; it and the phone (through `core/`, UniFFI) use the same crate, so
both ends read the same file with the same code and agree on every edge number.

| Job | Where | Why |
|---|---|---|
| Build a pack from an `.osm.pbf` | a computer: `tools/navpack` (`dtt-navpack`) | needs GBs of RAM for a country; later a static host can serve the files |
| Keep packs, send one to the camera | phone | the phone has the storage and the internet |
| Search a place | phone | needs a keyboard; the pack's search section is never read on the camera |
| First route | phone | the exact search holds every edge it reaches in RAM (10 MiB for Luxembourg, far more for a large country) and wants the graph in RAM too (Measured); a phone has both |
| Follow the route, draw, speak | camera | must work with the phone in a pocket or absent |
| Re-route | camera | a *rejoin* search from where the car is to any later point of the route, at most 4,000 edges (about 0.1 s of CPU). If that fails, a new search to the destination, leaning towards the goal (weight 2) and capped at 50,000 edges (about 1 s, 2.5 MiB); past the cap the screen stays at OFF ROUTE and the phone must send a new route |
| Saved places, recents | phone only | nothing about where the owner goes is stored on the camera beyond the active route |

The camera does not need the phone to keep going: re-routing is local. The route is kept in RAM
(`/tmp/nav/route.bin`), not on flash or the card, because writes to either cost the recorder
frames (CAMERA-ISSUES R22, and the flash measurements); so after a restart the app sends it again.

## Map packs

**Vector, one file per region** (`<id>.dttmap`, magic `DTTMAP01`). Pre-drawn pictures were
rejected on size: one zoom level of 256-pixel tiles at 2 m a pixel is about 20–40 KB per km² of
town, three or four levels are needed, they cannot rotate with the car or switch to night
colours, and names would be baked in one script. The vector pack carries, in sections each
listed in the header with offset, length and CRC-32:

- **Map tiles**, three levels of detail (street, town, country), features clipped to the tile,
  coordinates as varint deltas, names in a per-tile table (local name, and a Latin one when the
  local name is in another script). Each tile block carries its own CRC-32.
- **Routing graph**: fixed-size node and directed-edge records in spatial order (so a search
  reads neighbouring blocks), edge shapes, turn restrictions (via-node `no_*` and `only_*`),
  a cell index from position to edges for map matching. Edges carry class, speed, the posted
  limit when OSM has one, one-way (by being directed), roundabout, link, name and road number.
- **Search index** (phone only): places, streets and named points with a position.
- **Credit**: "© OpenStreetMap contributors", data date, the builder's version.

**Read in blocks with `pread`, never memory-mapped**: a card pulled out or unmounted under a
mapping kills the process with SIGBUS; a failed `pread` is an error the screen can show. A small
cache bounds RAM: in the shell 1 MiB of decoded tiles and 32 pages of 8 KiB.

**Never held open** (`CardSource`): the shell and the follower open the pack for each block that is
not in the cache, check that it is still the same file (length and time; vfat's inode numbers are
not stable), and close it. A file left open would make the unmount before a card format fail
(`EBUSY`), so a map on the screen or a route being driven would block the owner's format.

**Never written while driving.** camweb stores a pack only while the car is stopped (GPS speed
under 2 m/s, else `409 moving`; no fix counts as stopped). It arrives in signed chunks of 4 MiB
under a temporary name, each on the card before the next is asked for, is read back whole, then
renamed (API.md §20.2). The reader opens packs read-only. A pack is checked once, whole, at
upload; after that only the header CRC, and each 8 KiB page's CRC the first time it is read
after the pack is opened (reading 100 MB back from the card at every start would compete with
the recorder; checking a page on every read made a search ten times slower).

**Where and how much.** On the card under `/mnt/mmc/.dtt-maps/`. With cardv recording, the
sum of packs is capped at **192 MiB**: 250 MB already there + 201 MB of maps stays under cardv's
500 MB with a 49 MB margin, and camweb refuses an upload that would pass the cap
(`413 maps_full`). With our recorder (`recorderd`) cardv's check is gone and the cap is 2 GiB.
192 MiB at 9 MB/s is 22 s on the air.

**Any country.** A pack is built from any extract and an optional box. For a country larger than
the cap the builder writes one pack with full detail inside chosen boxes (home region) and only
roads of a chosen class and up (default: tertiary) elsewhere, so a route across the country
works on one graph. Routes across two packs are not supported.

## Builder and hosting

`dtt-navpack build IN.osm.pbf OUT.dttmap [--bbox W,S,E,N] [--detail W,S,E,N]... [--base-class C]`
runs on macOS, Linux and Windows (pure Rust; the PBF reader is ours, the only dependency is the
inflate crate already in the workspace). It also has `info`, `verify`, `render` (PNG),
`route`, `route-check`, `search` and `bench-draw`. Packs can be hosted as static files next to a small JSON index
(`dtt-map-index`, docs/CONTRACTS.md: id, name, URL, bytes, SHA-256, data date); the app fetches the index,
downloads over HTTPS and checks size, hash and id. Nothing is published now, and the app says so.

ODbL: the credit line is in the pack and is shown on the camera's map screen (bottom corner),
on the app's map and in the app's licence list.

## Drawing on the camera

`nav::render` draws polygons (water, green, built-up) and roads as anti-aliased thick lines into
an opaque RGBA buffer and returns the labels (text, place, importance) for the caller to draw
with its own fonts: the shell with its pre-rendered glyphs (a name with a character the font
lacks falls back to the Latin name, then to nothing), the app with Android's text. Labels are
horizontal; text along a curved street would need run-time glyph rotation.

The shell renders in a worker thread at low priority, so keys and the clock never wait for a
map. The map is redrawn at most once a second (twice above 60 km/h) and only when the car has
moved or turned enough to show; heading up or north up; the zoom follows the speed
(1.2, 2, 4, 8 m a pixel at 0, 30, 60, 90 km/h, with hysteresis) unless set by key. In north-up
the marker moves between map redraws with a small damage rectangle. The map is opaque, so the
video layer is off while it shows (recording goes on); one key goes back to the live view.

## Routing

Edge-based A* (state: the directed edge just driven), cost in whole milliseconds, turn
restrictions and no U-turns (except at a dead end) applied at each step, a turn across a junction
costs 4 s, roads for residents or destination only cost 5 minutes to enter (so they are used to
arrive, not to pass through), ferries 10. The heuristic is the straight distance at 130 km/h
(admissible).
Chosen over contraction hierarchies or partition overlays: those need a customisation step that
interacts with turn restrictions and I could not finish and prove them in this round, and with
the phone doing the first route the camera does not need them. Proved against a plain Dijkstra
written apart from the router, over the whole graph in memory, on random pairs (same cost to
the millisecond), plus validity checks on every route (edges connect, one-ways, restrictions,
no U-turn): `dtt-navpack route-check`.

The route travels as edge numbers plus the pack's id (`PUT /api/v1/nav/route`, signed), so the
camera checks it against its own pack and refuses a route for another pack.

Guidance works from the route's edges: turn angle from the shapes 20 m either side of the
junction, roundabout exit number by counting exits passed, the next road's name and number,
keep left or right at forks (a side road off the road being followed is not a fork). A manoeuvre
is said twice: early (250, 500 or 1,000 m by speed) and about five seconds before it; a second
one within 150 m is joined with "then". `dtt_nav::session` turns each into the clip ids of
voice/README.md; the speaker's owner must ask the pack for each id and chime when one is missing.

### The `nav` section

What the screen reads (`dtt_nav::session::section_json`), `null` without a route:
`{"state":"on|off|arrived","route":N,"turn":"left|right|slight_left|…|roundabout|arrive","exit":2,
"dist_m":300,"road":"<stored name>","left_m":12400,"left_s":840}`, or `{"state":"lost","route":0}`
when the follower had to give up (the card, the pack or a page of it is gone or damaged, or the
route does not fit the pack); it stays so until the phone sends a route again or removes it.
`route` changes with every new route and every way back after a wrong turn; the shell then reads
the follower's `/tmp/nav-follow/route.bin` (the route as it is driven now) again for the line.

Not handled: via-way restrictions, time-dependent restrictions and access, live traffic, lane
guidance, house numbers in search, routes across two packs.

## Camera processes

- `navd`, the add-on: draws the map for the shell, runs the drive for speedcamd, checks packs and
  routes for camweb. The only process that reads a pack beyond its header. **Built**, host-tested;
  run on the camera on 24 Dec 2026 (below).
- `shell`: compass, map and guidance screens. Shows navd's pictures; reads the `nav` section.
  **Built.**
- The follower: **built**, in speedcamd (`speedcam/src/guide.rs`, speedcam/README.md
  "Guidance"), which owns the speaker under cardv and under recorderd alike, so one process
  queues speed-camera alerts, turns and the rest reminder. With no route it costs one `stat` of
  `/tmp/nav/route.bin` every 5 s and nothing else. With one, a worker thread opens the pack
  with the route's id, runs `Navigator::fix` on the fixes speedcamd already gets (about 2 a
  second) and hands back the `nav` section and the clip ids; opening the pack and following it is
  navd's work, asked for on that thread, never on the one that speaks. It writes two small files in RAM, `/tmp/nav-follow/`:
  `route.bin` (the route as driven, for the shell's line) and `guidance.json` (the section, for
  camweb's `guidance`: when it changes, at most once a second, and every 5 s). A camera callout
  goes first: a turn waits while a callout is due or playing and is then said with its distance
  as it is now, cut to the manoeuvre alone, or dropped; never after its junction. A clip the
  voice pack lacks: a chime instead of the sentence. Host-tested as whole drives
  (`speedcam/src/guide_tests.rs`); **never run on a camera**.
- `camweb`: `/api/v1/nav/*` (packs, route, state), signed like other calls: API.md §20,
  feature `nav`. **Built**, host-tested (`camweb/tests/nav.rs`). A pack copied to the card's
  `.dtt-maps` folder with a computer works the same.
- `camweb mapstore`: the one writer of the folder. On the camera only root may write the card
  (the recorder mounts it so), and camweb is not root. So camweb checks, and this small mode of
  the same binary, run by the supervisor as `sdfix` with CAP_DAC_OVERRIDE, on demand, writes
  the chunks, names the checked file and removes files, in that folder only
  (`camweb/src/mapstore.rs`, CONTRACTS "Maps and the route"). **Built**, host-tested through its
  socket; the service entry, the `start:mapstore` rule and camweb's new group `gps` (to ask the
  mux whether the car moves) are in `services.toml` and `users.table` and pass the supervisor's
  checks of those files; a 21 MB pack went onto the camera's card this way on 24 Dec 2026.
- Speed limit for the overspeed warning: only while a route is followed and the car is on it,
  the limit of the route's edge under the car (if the map has one) stands in at a speed camera
  whose list entry has no limit: the "too fast" warning then works there. It changes nothing
  else: no warning away from cameras, none when the car is off the route, when the map has no
  limit for the road, or when the list has its own limit. Without a route nothing looks at the
  map (`dtt_nav::matcher::road_at` would do it; nobody calls it, so that no pack is open while
  nothing is navigated).

## Hostile files

A pack or a route may come from anywhere, so every reader treats the file as an opponent's:

- Checksums only say the file is the one that was built. Behind them every number is checked
  where it is used: offsets and lengths against their section, node and edge numbers against
  the counts, and limits on what one read may allocate or loop over: a tile 1 MiB, 64 ways out
  of a junction, 20,000 points in a line, 20,000 edges in a cell, 200,000 points in a route's
  line, 50,000 edges in a route. The largest in the four real packs: 100 KB, 6, 205 and 1,086
  (`dtt-navpack verify` prints them; the builder refuses to write a pack beyond a limit).
- Costs add up saturating; a search stops at its settle limit whatever the graph says.
- `nav/tests/hostile.rs` damages the town pack 600 times in random places, puts the checksums
  right again and drives every reader over it: open, verify, draw, match, route, the line,
  re-join, the follower, search. It also cuts and grows the file, and feeds made-up routes.
  The rule tested: an error or a wrong map, never a panic, and no allocation beyond the limits.
- What this does not cover: a pack that is valid and lies (a road that is not there). The
  owner chooses where packs come from.

## Stages

1. Compass screen. 2. Pack format, builder, reader, renderer. 3. Map screen. 4. Routing, map
matching, guidance, re-routing. 5. Guidance screen and voice. 6. App. 7. Speed limit from the map.

Status and what only the camera can prove: see "Status" below (updated with each stage).

## Measured

On a Mac (M-series) unless said. "Camera" figures are **estimates**: ARM instruction counts of
the same code built for the camera's CPU, run under `qemu-arm -cpu cortex-a7` with the `insn`
plugin (docs/research/toolchain.md), at 1.0–1.5 cycles an instruction and 800 MHz. They leave
out the card and the recorder's share of the CPU.

**Packs** (Geofabrik extracts, December 2026; `dtt-navpack build`):

| Region | `.osm.pbf` | Pack | Junctions | Edges | Restrictions | Build |
|---|---|---|---|---|---|---|
| Monaco | 0.7 MB | 0.22 MB | 1,332 | 2,321 | 43 | under 1 s |
| Liechtenstein | 3.5 MB | 1.5 MB | 10,749 | 23,078 | 78 | under 1 s |
| Malta | 9.1 MB | 5.6 MB | 44,758 | 96,221 | 413 | 1 s |
| Luxembourg | 48 MB | 21 MB | 112,701 | 250,183 | 1,595 | 3 s |

A pack is about half its extract, so the 192 MiB cap holds an extract of roughly 400 MB whole;
larger countries need `--detail` boxes. No country of that size has been built yet.

**Drawing** one 896×440 frame (Luxembourg city, a drive, tiles cached):

| Scale | Mac | ARM instructions | Camera, estimated |
|---|---|---|---|
| 1.2 m/px (stopped) | 3.4 ms | 27 M | 35–50 ms |
| 2 m/px (town) | 4.3 ms | 33 M | 40–60 ms |
| 4 m/px | 6.9 ms | 47 M | 60–90 ms |
| 8 m/px | 5.3 ms | 33 M | 40–60 ms |

At one frame a second that is 4–9 % of one core, in a thread at nice 15. Not in these figures:
copying the picture to the screen (394,000 pixels to ARGB4444 once per frame) and reading tiles
from the card when the car enters new ones.

**Routing** (`dtt-navpack route-check`, random pairs of points on random edges):

| Pack | Pairs | Wrong | Mean route | Edges settled, mean / most | Mac, mean / longest |
|---|---|---|---|---|---|
| Monaco | 1,000 | 0 | 2.6 km | 847 / 2,247 | 0.5 / 1.3 ms |
| Liechtenstein | 1,000 | 0 | 10 km | 8,198 / 23,007 | 5.8 / 49 ms |
| Malta | 500 | 0 | 17 km | 36,313 / 94,552 | 25 / 70 ms |
| Luxembourg | 400 | 0 | 40 km | 70,974 / 244,404 | 55 / 198 ms |

"Wrong" counts routes that do not add up to their stated time, use a forbidden turn, or differ
in cost from the plain Dijkstra. Turn restrictions changed the answer for 77 to 156 of the pairs
in each pack. A pair "without a way" (1 to 46 per pack) is one the Dijkstra cannot join either.

- The time heuristic prunes little: a search reaches a third of Luxembourg on average and
  nearly all of it at worst, 44 bytes an edge (10.6 MiB at worst). That is why the phone does
  the first route, and why a country of millions of edges needs a better method (contraction
  or landmarks) before even a phone routes across it quickly. Not done.
- Leaning towards the goal (weight 2): 2.4 times fewer edges; of 400 Luxembourg pairs 6 came
  out slower than the fastest route, 3.8 % at worst. With the camera's cap of 50,000 edges, 323
  of the 400 were found; the other 77 (long ones) hit the cap.
- ARM: about 10,000 instructions an edge settled with the graph's pages cached. The way back
  after a wrong turn (4,000 edges at most): about 50 M instructions, 65–100 ms on the camera.
  A capped new route (50,000 edges): about 0.5 G, 0.6–1 s of one core.
- A search needs its pages in the cache: with 64 pages (0.5 MiB) one 39 km Luxembourg route
  reads 54,762 pages and takes 160 ms on the Mac; with 512 pages (4 MiB), 537 reads and 68 ms.
  On the camera those reads come from the card or Linux's page cache; which, and how long they
  take while recording, is not known.
- After a wrong turn in 1,000 Liechtenstein routes a way back was found in 708 of 709 tries
  within 4,000 edges; each was valid and none beat the best route from there.

**Search**: "rue de la gare" in Luxembourg's 493 KiB search section: 19 ms on the Mac.

**Size and memory on the camera**

- `shell` grows by 138,160 bytes (1,603,884 → 1,742,044; 78 KB gzipped): renderer, reader,
  router and the screens.
- RAM, only while the map is on the screen: two pictures of 1.58 MB, up to 1 MiB of decoded
  tiles, 256 KiB of pages, the route's line (8 bytes a point): about 4.4 MiB. Leaving the map
  frees all of it. The compass costs nothing.
- CPU when the map is not shown: none (the thread sleeps).
- The follower in speedcamd: the `dtt` binary grows by 79,432 bytes (5,484,468 → 5,563,900;
  46 KB gzipped). Without a route no memory and one `stat` in 5 s; with one, estimated from the
  code (speedcam/README.md "Guidance"): about 0.5 MiB for a 100 km route, well under 0.1 % of
  one core, and a search of 0.1 to 1 s after a wrong turn. Not measured on a camera.

## Status

| Stage | State | Proved by |
|---|---|---|
| 1 Compass | done | shell tests, `shell/sim/nav.script` pictures |
| 2 Pack, builder, reader, renderer | done | `cargo test -p dtt-nav -p dtt-navpack`; four real packs built, verified, drawn and looked at |
| 3 Map screen | done | shell tests (`nav_tests.rs`), simulator pictures |
| 4 Routing, matching, guidance, re-routing | done as a library | `nav/tests/route.rs`, `nav/tests/session.rs`, `dtt-navpack route-check` above |
| 5 Guidance screen and voice | done, **never run on a camera** | the screen: shell test and `shell/sim/guide.script` pictures, fed by a scripted `nav` section. The follower in speedcamd: `speedcam/src/guide_tests.rs` drives the fixture town with simulated fixes through the real daemon state: to the destination with a wrong turn, with a speed camera 60 to 260 m before a turn, with the pack gone on the way, with no map, a broken route and a damaged pack, and in each of the eight voice packs |
| 6 App | done; import, send and removing the add-on run on a phone and camera (24 Dec 2026), planning a route not | API.md §20 in camweb with the card writer, and dtt-core's client (`camweb/tests/nav.rs`). The app (app/README.md "Navigation"): maps imported or downloaded, sent and removed; a place by name, long press, saved place or `geo:` link; the route planned on the phone from the camera's position; start and stop. `NavTest`, `NavLogicTest`, and `CoreCamwebTest` through the real bindings against a real camweb. Progress comes from the follower's `guidance` |
| 7 Speed limit from the map | a small part | on a followed route only, for the "too fast" warning at cameras without a limit of their own ("Camera processes"); checked in the drive tests. No limit on the screen, none without a route |

Measured on the camera, 24 Dec 2026 (recorderd recording 4K, front camera only, Luxembourg pack, 896×392):
a frame takes 54 ms at 1 m per pixel, 91 at 2.5, 186 at 6 and 173 at 20 (medians of 24; the slowest 348);
navd uses 2.2 MB; no recorded frame was lost, neither then nor while the pack was sent.

Only the camera can prove:

- the real time to draw a frame and to show it, and that recording drops no frame meanwhile;
- reading a pack from the card while the recorder writes to it (latency, frames);
- sending a pack at all: the card writer's service entry, its capability and the socket's
  group, the `start:mapstore` rule, camweb reading the mux as a member of `gps`;
- what an upload costs the recorder: 4 MiB chunks arrive at up to 9 MB/s and each is synced to
  the card the recorder is writing to (only while the car stands, but parked recording goes
  on), then the whole file is read back once (estimated 10 s per 100 MB; not measured);
- that cardv tolerates packs up to the 192 MiB cap next to its own files (R16 says 500 MB of
  foreign files is the limit; the margin is ours);
- the map and the heading under cardv, where the `gps` section lags about 4 s: the marker will
  trail the car by that much until the screen reads the GPS mux itself;
- GPS course quality at walking speeds (the compass holds the last heading under 1.5 m/s);
- prompt timing by ear, and every clip of a real voice pack;
- the follower at all: that the `speedcam` user reads the card's `.dtt-maps` and
  `/tmp/nav/route.bin` and may make `/tmp/nav-follow`, that camweb and the shell read what it
  writes there, how long the pack's pages take from the card while the recorder writes, and
  what cardv's speaker does with a turn right after a camera callout.

Only a phone can prove: the app's two screens at all (layout, the keyboard over the sheet, the long
press on the map, right-to-left), Android's file picker handing over a large pack, a `geo:` link from
another app, and an upload that goes on after the screen is left.

Known gaps: names are horizontal and in the one font with Latin-1, so a street named only in
another script shows its Latin name or its number, else nothing; the route's first and last
metres are the nearest road, not a house; a destination across a ferry floods the search; no
arrows on the guidance panel, words only.
