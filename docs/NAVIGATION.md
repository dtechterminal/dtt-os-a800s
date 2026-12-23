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

## Who does what

One Rust crate, **`nav/`**, with no dependencies: the pack format and reader, the map renderer,
map matching, the router, guidance. The camera links it into `shell` (drawing) and `navd`
(following a route, speaking); the phone gets it through `core/` (UniFFI). So both ends read the
same file with the same code and agree on every edge number.

| Job | Where | Why |
|---|---|---|
| Build a pack from an `.osm.pbf` | a computer: `tools/navpack` (`dtt-navpack`) | needs GBs of RAM for a country; later a static host can serve the files |
| Keep packs, send one to the camera | phone | the phone has the storage and the internet |
| Search a place | phone | needs a keyboard; the pack's search section is never read on the camera |
| First route | phone | A* over a region takes the camera's CPU tens of seconds (Measured); the phone does it in well under a second |
| Follow the route, draw, speak | camera | must work with the phone in a pocket or absent |
| Re-route | camera | a *rejoin* search from where the car is to any later point of the route: small and bounded. If that fails, a full A* to the destination in the background, capped in memory; if the cap is hit the screen says so and the phone can send a new route |
| Saved places, recents | phone only | nothing about where the owner goes is stored on the camera beyond the active route |

The camera never needs the phone to keep going: a route survives a restart
(`/data/nav/route.bin`, written only when the phone sends one), and re-routing is local.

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
cache (default 2 MiB of decoded tiles in the shell, 1 MiB of graph blocks in navd) bounds RAM.

**Never written while driving.** camweb stores a pack only while the car is stopped (GPS speed
under 2 m/s, else `409 moving`), streams it to a temporary name, checks the SHA-256 the phone
signed, then renames it. The reader opens packs read-only. A pack is checked once, whole, at
upload; after that only the header CRC and each block's CRC as it is read (reading 100 MB back
from the card at every start would compete with the recorder).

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
`route` and `bench`. Later, packs can be hosted as static files next to a small JSON index
(`id`, name, box, bytes, SHA-256, data date); the app would fetch the index, download over HTTPS
and verify the hash. Nothing is published now.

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

Edge-based A* (state: the directed edge just driven), cost in seconds, turn restrictions and
no U-turns applied at each step, a heuristic of straight distance at 130 km/h (admissible).
Chosen over contraction hierarchies or partition overlays: those need a customisation step that
interacts with turn restrictions and I could not finish and prove them in this round, and with
the phone doing the first route the camera does not need them. Proved against a plain Dijkstra
on the same graph on random pairs (same cost), plus validity checks on every route (edges
connect, one-ways, restrictions, no U-turn).

The route travels as edge numbers plus the pack's id (`PUT /api/v1/nav/route`, signed), so the
camera checks it against its own pack and refuses a route for another pack.

Guidance works from the route's edges: turn angle from the shapes, roundabout exit number by
counting exits passed, the next road's name and number, keep left or right at links. Prompts at
distances that scale with speed. Voice through the camera's speaker (clip ids in
voice/README.md); when the installed voice lacks a clip, a chime.

Not handled: via-way restrictions, time-dependent restrictions and access, live traffic, lane
guidance, house numbers in search, routes across two packs.

## Camera processes

- `shell`: compass, map and guidance screens. Reads packs (renderer) and the `nav` feed.
- `navd` (an applet of `dtt`, like speedcamd: not critical, nice 5, never touches the recorder):
  reads the GPS mux, matches the position to a road, follows `/data/nav/route.bin`, re-routes,
  speaks, serves `/tmp/nav.sock` (`nav` section: position, road, limit, next manoeuvre,
  distance, time left, state). Offers speedcamd `limit and road at the current position`.
- `camweb`: `/api/v1/nav/*` (packs, route, status), signed like other calls (docs/API.md).

## Stages

1. Compass screen. 2. Pack format, builder, reader, renderer. 3. Map screen. 4. Routing, map
matching, guidance, re-routing. 5. Guidance screen and voice. 6. App. 7. Speed limit from the map.

Status and what only the camera can prove: see "Status" below (updated with each stage).

## Measured

(Filled in by each stage.)

## Status

Design only.
