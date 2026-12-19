# dtt: the camera image's multi-call binary

One static ARMv7 musl executable, `/usr/bin/dtt`, holds every DTT OS daemon that runs from
the slot. The slot is a gzip initramfs that U-Boot reads in one piece and the kernel unpacks
into RAM, so each separate binary's own copy of std, musl, serde and the rest cost slot space
and RAM.

| | gzipped | raw |
|---|---|---|
| camweb, shell (powerd, stockbridge), netd, dtt-supervisor, cardv-wrapper, dtt-updater, perfd as seven binaries | 3,936,890 B | 7,256,356 B |
| the same as `dtt` | 2,097,930 B | 4,018,132 B |

(`gzip -9` of each file, 19 Dec 2026; the slot itself uses pigz, os/README.md.)

## How an applet is chosen

- By the name it was started under: the image links `/usr/bin/camweb`, `netd`, `shell`,
  `dtt-supervisor`, `cardv-wrapper`, `dtt-updater` and `perfd` to `dtt`
  (`os/package/dtt-bins/dtt-bins.mk`, `DTT_BINS_APPLETS`). The supervisor starts
  `exec[0]` as given, so `services.toml`, the scripts and `pidof camweb` see the same names
  as before. A `/pkg/<slot>/bin/<name>` override (supervisor `pkg_override`) can be a
  separate binary or a copy of `dtt` under that name.
- By the first argument: `dtt camweb -data …` starts the binary again under the applet's
  name (`/proc/self/exe`, `argv[0]` = the applet), so every applet parses its arguments as
  it always has. `dtt --list` prints the applets.

Every applet runs its own crate's `main`, compiled here from that crate's main file
(`#[path]` modules in `src/main.rs`; those `main`s are `pub(crate)` for this). Nothing is
copied, and host builds and tests keep the separate binaries; only `os/build.sh` builds
`dtt` (`--features camera`: shell's `stockbridge` and `powerd`).

Privileges do not change: each service still gets its own user, groups and capabilities from
the supervisor (`services.toml`). No file capabilities or setuid bits are used anywhere in
the image (`os/board/a800s/permissions.txt` even drops busybox's).

shell's counting allocator (for `shell bench`) is the global allocator of every applet; it
only adds two relaxed atomic counters per allocation, and each process counts its own heap.

## Not in `dtt`

recorderd's camera build. The SigmaStar backend `dlopen`s the camera's MI libraries, which
are glibc 2.30; a static musl binary cannot load them, so recorderd is a dynamic glibc binary
(`recorderd/build.sh`, 779,572 B gzipped, 748,118 B with the slot's `pigz -11`) and stays its own file; lab images with `DTT_LAB_RECORDER=1` run it from the card. Building every daemon
against the vendor glibc instead would make the supervisor and the updater depend on the
vendor image in `customer`, which recovery must not.

## Tests

`cargo test -p dtt-multicall`: dispatch by name, the applet list matches `DTT_BINS_APPLETS`,
and every `/usr/bin` program `services.toml` starts is an applet (or recorderd).
`tests/links.rs` runs the built binary through links named after applets, as the supervisor
starts services (also the on-demand `dtt-updater serve` camweb asks for with
`start:updater`), and as `dtt APPLET`.
