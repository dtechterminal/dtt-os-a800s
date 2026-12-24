# navd: maps and route guidance as an add-on

navd draws the map on the camera's screen, follows a route and checks the map packs and routes a
phone sends. It is **not in the firmware** (owner, 24 Dec 2026: new features are not bundled into
the image). The app installs it when the owner wants navigation, and removes it again. A camera
without it is as before: no map screen, no key hint for it, no route taken; the compass stays.

One static program (542 KB, 281 KB as a package) in `/pkg/<slot>/bin/navd`, beside the
release's other overrides. Everything else only has the small client in this crate.

## Processes

| Who | Asks navd for |
|---|---|
| shell (`shell/src/mapview.rs`) | the map picture (`draw`) |
| speedcamd (`speedcam/src/guide.rs`) | the drive: `follow` a route, then one `fix` after the other, answered with the step (state, prompts, the route as driven) |
| camweb (`camweb/src/v1/nav.rs`) | `verify` an uploaded pack, `check` a route against its pack |

- The supervisor starts it when camweb asks (`start:navd`; service `navd` in `services.toml`,
  `on_demand`, `pkg_override`). `start` answers `not installed` while there is no program. The
  shell, which is root, asks the supervisor too. It exits after 120 s without a client, but
  not while a route is stored, because speedcamd may not start it.
- User `navd`, group `dtt-nav`, no capabilities; reads `/mnt/mmc/.dtt-maps` and nothing else of
  the owner's. It opens no network socket, writes nothing and logs no place, name or id.
- A client that loses navd says so once and tries again; recording, speed cameras and the rest of
  the screen do not depend on it.

## Protocol

Socket `/tmp/navd.sock`, 0660, group `dtt-nav`. Each message is a u32 LE length of a JSON object, a
u32 LE length of a blob, the JSON, the blob (`src/wire.rs`, with the limits). Requests on one
connection are answered in order; a connection is one drawer or one drive. The JSON is
`{"op":"draw"|"follow"|"fix"|"check"|"verify",…}`; pictures and routes are the blobs. Client and
program are always of the same release (below), so the protocol has no version.

## The package

`tools/release/package-camera.sh --navd` signs it as `dtt-navigation-VERSION.dttpkg` with the
release key: a package with the one component `navd`, scope `service`, and the version and counter of
the camera release. The updater takes it only on a camera that runs exactly that release
(updater/README.md "Add-ons"), and it needs no A/B set-up. An update of the camera, over Wi-Fi or
by SD card, drops it; the app then installs the new release's by itself while route guidance is on.

## Code map

`src/lib.rs` names and paths · `wire.rs` framing · `client.rs` the client, all the firmware links ·
`draw.rs` `drive.rs` the work, on `dtt-nav` · `server.rs` sessions (feature `server`, off for
clients in the firmware) · `main.rs`. `Navd::Here` runs the server's code in the caller's process:
tests, the shell simulator and `camweb -mock`.

## By hand on a lab image

A development image has version 0.0.0 and counter 0, which no package can have. Copy the program:
`os/out/navd` to `/pkg/a/bin/navd`, mode 0755, then `chown -Rh updater:updater /pkg/a/bin`: the
updater cannot remove it from a folder that root made (24 Dec 2026).
