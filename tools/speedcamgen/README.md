# speedcamgen

Makes the speed-camera lists the app downloads for every country except India (India has a better
one, netbus.in) and the countries that ban camera warnings (below). `.github/workflows/speedcams.yml` runs it once a week and puts the result on the
branch `speedcam-data`; the app reads `index.json` and the `<CC>.json` of the countries its owner
picked from there as plain files.

```sh
speedcamgen query LU                                   # the question asked for one country
speedcamgen fetch --raw raw LU EE SI                   # ask (without codes: every country)
speedcamgen build --raw raw --out out --previous last  # make the files
```

## Why prepared files

- Phones do not load OpenStreetMap's servers: one weekly run asks for all of them.
- GitHub sees that a phone reads, say, `SI.json`: a country, never a position.
- A phone asks for the index once a day (`ETag`: usually a 304) and for a country's file only when its
  checksum in the index changed.

The run asks two Overpass servers that allow any project, in turn when one is busy:
`overpass.private.coffee` and `maps.vk.com`. Not `overpass-api.de`, which is for people who edit
the map. It asks for one country at a time with 10 s between them, 30 s after a failure. A
country that fails is asked for again after all the others, four times at most. Countries without a
list come first, then the list that changed longest ago (`--previous`), because the run ends after
5 hours: the first one, on 24 Dec 2026, went by the alphabet and got as far as Iceland. It stops
when no server answers. (On 23 and 24 Dec 2026 the first was overloaded and the second did
the work.) `--endpoint` names others. Without any of them the same tags can be read from a planet
file: ~90 GB, too much for a weekly run now.

Turning it on is the owner's step: the repository variable `SPEEDCAM_LISTS` = `on`, then "Run
workflow" once. Schedules run from the default branch only, and GitHub stops them in a public
repository after 60 days without a commit.

## Countries without a list

`BANNED` in `src/main.rs`: no list is made where the law forbids drivers a device or an app that
warns of speed cameras. As read on 24 Dec 2026:

| | |
|---|---|
| Germany | Road traffic regulations (StVO) § 23 (1c) |
| France, with Guadeloupe, French Guiana, Martinique, Réunion and Mayotte | Only "danger zones" may be shown, not cameras |
| Switzerland, Liechtenstein | Warning devices are banned, navigation with camera warnings too |
| North Macedonia, Turkey | On Organic Maps' list of countries that prohibit camera warnings |
| Bosnia and Herzegovina, Serbia | Any means of detecting or reporting speed checks |

This is not legal advice and may be incomplete: rules change, and other countries have rules of
their own. The app tells its user to check them. A country added to `BANNED` disappears from the
published lists with the next run.

## What is in a list

`<CC>.json` has one record a line with the fields of netbus.in's records: `id`, `lat`, `lon`,
`type` (`speed_fixed`, `speed_average`, `red_light`), `speed_limit_kmh`, `bearing` (the course of
the traffic it watches) and `bidirectional`. `src/cameras.rs` says where the course comes from: the
enforcement relation, the `direction` tag, or the shape of the road beside the camera.
Two-way with a bearing means "either way along this line"; without a bearing nothing is known.

An incomplete answer is never used, and a list that suddenly loses over 40% of its cameras is not
believed: the last one stays.

On the map data of 23 Dec 2026:

| | cameras | with a limit | one direction | two-way, line known | no direction |
|---|---|---|---|---|---|
| Estonia | 91 | 91 | 74 | 13 | 4 |
| Finland | 1,044 | 981 | 777 | 241 | 26 |
| Luxembourg | 48 | 48 | 24 | 24 | 0 |
| Slovenia | 284 | 282 | 45 | 220 | 19 |

How complete a country is depends on its mappers.

## Licence

The lists are a database derived from OpenStreetMap: © OpenStreetMap contributors, ODbL 1.0. Each
file says so, and the app shows it. The fixture in `tests/fixtures` is made by hand and holds no
map data.
