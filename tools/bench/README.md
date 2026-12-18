# dtt-bench: CPU cost of the camera's hot paths

Measures what our code costs on the A800S CPU (SigmaStar SSC8629G, presumably 2× Cortex-A7):
request verification, pairing, Ed25519, SHA-256 and ChaCha20-Poly1305 over 4 MiB fragments, and
the live fMP4 relay. It calls the same code camweb runs (`dtt-core`, `camweb::live`). Results and
the decisions they support are in [docs/research/toolchain.md](../../docs/research/toolchain.md).

Status: builds for the host and for `armv7-unknown-linux-musleabihf`. Instruction counts measured
under qemu-arm (`-cpu cortex-a7`). The SD-card script was run in an emulated `linux/arm/v7`
container. **Not yet run on the camera.**

## Workloads

| Name | One operation |
|---|---|
| `hmac-verify` | `Verifier::verify` of a signed `GET /api/v1/status`: header parse, canonical string, HMAC-SHA256, nonce cache |
| `pair-camera` | `PairingServer::start`: the camera's SPAKE2 side |
| `pair-full` | A whole pairing, both sides, up to the opened bundle |
| `ed25519-sign` | `DeviceKey::sign` of a 2 KiB incident manifest |
| `ed25519-verify` | Ed25519 verify of that signature |
| `sha256-4m` | SHA-256 of a 4 MiB fragment |
| `manifest-4m` | `ManifestBuilder::add_fragment` of 4 MiB: fragment hash plus running file hash (2× SHA-256) |
| `chacha20poly1305-4m` | ChaCha20-Poly1305 over 4 MiB in place (S7, encrypted recordings) |
| `fmp4-relay` | 1 MiB of H.265 through `parse_rtp` → `Depacketizer` → `LiveMuxer` → `frame` (25 fps, 40 KiB key frame every 25 frames, 8 KiB frames between, MTU 1400) |

## Commands

```
dtt-bench info                       # AT_HWCAP flags, /proc/cpuinfo, cpufreq
dtt-bench list
dtt-bench run [NAME...]              # wall clock: best of three batches, with spread
dtt-bench all                        # info + run
dtt-bench count NAME N [--setup-only]  # for instruction counting under qemu
```

`run` prints the time per operation and what it means against PLAN §7 (for example "% of one
core at 60 / 80 Mbit/s"). Exit status 0 on success, 2 on a usage error. It writes nothing:
no files, no sockets.

## Build

```sh
tools/bench/build.sh        # three camera binaries + SD-card scripts into tools/bench/dist/
cargo run --release -p dtt-bench -- run    # on the host, for a quick check
```

| Binary | Profile | CPU features |
|---|---|---|
| `dtt-bench-z` | the workspace release profile (what camweb ships) | ARMv7 + VFPv3-D16 (Rust's target default) |
| `dtt-bench-o3` | `opt-level = 3` everywhere | same |
| `dtt-bench-o3-a7` | `opt-level = 3`, `-C target-cpu=cortex-a7` | NEON, VFPv4, D32, integer divide: **SIGILL on a CPU without them** |

Allocator candidates (Rust-only, MIT/Apache): `--features dtt-bench/alloc-dlmalloc` or
`--features dtt-bench/alloc-rlsf`. The default is the system allocator (musl's).

## Instruction counts under qemu

QEMU 11.1.4 built with plugins (`--target-list=arm-linux-user --enable-plugins`), then for each
workload: instructions per operation = (count of `count NAME N`) − (count of
`count NAME N --setup-only`), divided by N.

```sh
qemu-arm -cpu cortex-a7,neon=off,vfp-d32=off \
  -plugin build/tests/tcg/plugins/libinsn.so,inline=on -d plugin \
  dtt-bench-z count sha256-4m 2
```

`neon=off,vfp-d32=off` makes qemu refuse NEON and D16–D31, so a baseline build that runs there
needs neither. Instruction counts are not cycles: the camera run replaces the estimates.

## On the camera (owner, after Phase 0)

Read-only: the script copies the binaries to `/tmp` (RAM), runs them, reads `/proc` and `/sys`,
and writes one report to the SD card. It writes nothing to flash, sends no recorder command and
loads no module. It takes about a minute, with one CPU core busy.

1. `tools/bench/build.sh`, then copy `tools/bench/dist/*` to the SD card root:
   ```
   /autorun_bench.sh
   /bench/bench.sh
   /bench/dtt-bench-z
   /bench/dtt-bench-o3
   /bench/dtt-bench-o3-a7
   ```
2. Either power on with the card in (350d firmware autorun: the launcher moves itself to
   `/Autorun_completed/` and starts the script 60 s after boot, so the recorder is running), or
   with telnet: `sh /mnt/mmc/bench/bench.sh`.
3. The report is `/bench/out/bench-<date>.txt` (and `/bench/last_run.txt` for the launcher).
   It holds `/proc/cpuinfo`, the cpufreq settings, the load before and after, the
   `AT_HWCAP` flags and the three result tables. `dtt-bench-o3-a7` runs only if the `Features` line
   of `/proc/cpuinfo` lists `neon`, `vfpv4`, `idiva` and `vfpd32`.
4. Run it twice (recording and, if possible, not recording) and keep both reports. The numbers
   include contention with `cardv`: use the fastest batch (`time/op`) for cost, `spread` for noise.

Remove `autorun_bench.sh` from `/Autorun_completed/` afterwards, or leave it: it never runs from
there.

## Licences

`dtt-core`, `camweb` (ours), `chacha20poly1305`, `ed25519-dalek` (BSD-3-Clause), `sha2`, `libc`
(MIT OR Apache-2.0, all already in the lockfile). Optional: `dlmalloc` 0.2.14 (MIT/Apache-2.0),
`rlsf` 0.2.3 (MIT/Apache-2.0) with `const-default` 1.0.0 (MIT) and `rustversion` 1.0.23
(MIT OR Apache-2.0). Versions checked on crates.io on 18 Dec 2026.
