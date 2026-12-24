# nav: offline maps and routes

The pack format, its reader, the map renderer, map matching, the router, guidance and place
search, for the camera and (later, through `core/`) the phone. No dependencies. The design,
the measurements and what is not built are in [docs/NAVIGATION.md](../docs/NAVIGATION.md).

| Module | What |
|---|---|
| `format`, `tile`, `build` | the `.dttmap` file: header, sections, tiles; writing one from roads, areas and places |
| `reader` | a pack read in 8 KiB pages with a small cache; each page's CRC checked on first read |
| `render`, `raster` | the map as an RGBA picture, day or night, any scale and rotation; names returned for the caller's fonts |
| `matcher` | which road a position is on; `road_at`: the limit and road there |
| `route` | fastest route with turn restrictions; the way back after a wrong turn |
| `guide`, `follow`, `session` | manoeuvres, progress along a route, what to say (clip ids), the route as bytes, the `nav` status section |
| `search` | places, streets and points by name |
| `fixture` | a made-up town with every case the tests need |

```sh
cargo test -p dtt-nav
cargo run --release -p dtt-navpack -- build IN.osm.pbf OUT.dttmap   # tools/navpack: all commands with no arguments
cargo run --release -p dtt-navpack -- route-check OUT.dttmap        # random routes against a plain Dijkstra
```

Map data © OpenStreetMap contributors, ODbL; every pack carries the credit and the screens show it.
Test extracts are kept outside the repo.
