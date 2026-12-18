# Compiler and toolchain optimisation

18 Dec 2026. What the CPU is (from vendor files, before Phase 0), what each compiler and build option
costs or saves on the camera and in the Android app (measured), what was applied, and what waits
for Phase 0 or the owner. Bench tool: [tools/bench](../../tools/bench/README.md).

## Summary

Applied (each measured below):

1. Workspace `Cargo.toml`: the crypto crates (`sha2`, `hmac`, `hkdf`, `digest`, `block-buffer`,
   `chacha20`, `poly1305`, `chacha20poly1305`, `universal-hash`, `curve25519-dalek`,
   `ed25519-dalek`, `spake2`) at `opt-level = 3` inside the size-first profile. SPAKE2 pairing
   −16% instructions, Ed25519 −13 to −15%, SHA-256 −4%; camweb +31 KB (+1.8%), arm64 Android
   library +21 KB. The rest of the profile stays: `opt-level = "z"`, fat LTO, one codegen unit,
   `panic = "abort"`, strip.
2. App release builds: R8 full mode with code shrinking and resource shrinking. Release APKs: full
   80.2 → 46.2 MB, live 39.9 → 2.5 MB (dex 37.9 → 4.9 MB). Keep rules for UniFFI and JNA in
   `core-bridge/consumer-rules.pro` (checked by running the host tests against R8 output: 17 of 17
   pass; without `-keepattributes RuntimeVisibleAnnotations` all 6 host smoke tests fail).
3. `androidx.profileinstaller` 1.4.1 declared explicitly (Compose brought 1.4.0), so the library
   baseline profiles in the APK are installed on sideloaded (GitHub) installs.
4. `tools/bench`: benchmark binary for qemu instruction counts and for one read-only run on the
   camera, with build and SD-card scripts.
5. `.cargo/config.toml`: `-C target-cpu=cortex-a7` (NEON, VFPv4, D32, idiv) for
   `armv7-unknown-linux-musleabihf`, applied 19 Dec 2026 after Phase 0 `/proc/cpuinfo` showed
   `neon vfpv4 idiva idivt vfpd32`. Stripped camera binaries: dtt-updater 937,452 → 871,420
   bytes, camweb 1,783,476 → 1,777,156, dtt-supervisor −272, netd −744, cardv-wrapper +264.
   `tools/bench/build.sh` sets `RUSTFLAGS` (which replaces the config's flags; an empty
   `CARGO_TARGET_<triple>_RUSTFLAGS` does not), so `dtt-bench-z` and `-o3` stay at the baseline
   CPU. The on-camera bench has not run yet.

Not applied, waiting for evidence or a decision:

| Option | Waits for | Exact switch |
|---|---|---|
| `opt-level = 3` for the crate that will encrypt recordings (S7) | S7 decision (Phase 2) | `[profile.release.package.recorderd] opt-level = 3` (or keep the AEAD call in a non-generic function in an opt-3 crate) |
| PGO for camera binaries | nightly (no profiler runtime for this target on stable) | not possible on stable 1.100 |
| `-Z build-std` + `panic_immediate_abort` | nightly | not adopted (stable-only policy) |
| Drop x86_64 from release APKs, or per-ABI APKs | owner (D16 release layout) | `ndk { abiFilters }` per build type, or `splits { abi { … } }` |
| App-specific baseline profile | a phone, and either a JUnit exception or manual capture | see "Baseline profiles" |
| A different allocator for camweb | camera measurement (no CPU case under qemu) | `#[global_allocator]` in `camweb/src/main.rs` |

## 1. The camera CPU

### Evidence (no device)

Vendor files from the stock 2.2.31ww image (`~/a800s-firmware/350d-2.2.31ww-OTA-repo/extracted/FW_DR2800.bin`,
split with `fwtool split`; rootfs is gzip+cpio, customer is squashfs). Nothing from them is in the
repo. Tools: `arm-linux-gnueabihf-readelf -A`, `objdump -d` (binutils 2.40), Debian bookworm.

| What | Where | Says |
|---|---|---|
| ELF build attributes, 166 ELF files | rootfs and customer | All `Tag_CPU_name "7-A"`, `Tag_CPU_arch v7`. FP: 57 files `VFPv3-D16` (busybox, glibc's `ld-2.30.so`, `cardv`, `zkgui`, `libzkgui.so`), 39 `VFPv3` + `NEONv1`, 4 `VFPv4` + `NEONv1 with Fused-MAC` + `Tag_DIV_use: Allowed in v7-A with integer division extension` (`lib/libADAS_LINUX.so`, `lib/libMD_LINUX.so`, `lib/libmi_ive.so`, `lib/libAPC_LINUX.so`), 64 `VFPv2` (kernel modules, soft-float) |
| NEON and D16–D31 in code that runs while recording | `rootfs/lib/libispalgo.so` (ISP algorithms; no `getauxval`, `/proc/cpuinfo` or `hwcap` string in the file) | `pAWB_Ccm_Inter` (AWB colour matrix) uses `vmov.i32 d16, #0` and `vaddl.s16 q8, …` (Advanced SIMD); `pAE_GetBV` (auto exposure) uses `d16`/`d17` (needs 32 D registers) |
| NEON, VFPv4 FMA and `sdiv` in ADAS | `lib/libADAS_LINUX.so` (linked by `bootconfig/bin/cardv`, DT_NEEDED) | `fcws_process`: `sdiv r3, r3, r1`, `vld1.8`, `vmov.i32 q14, #255`; 9 functions with `vfma`/`vfms` |
| Kernel-mode NEON | `bootconfig/modules/4.9.84/mhal.ko`, `mi_ldc.ko` | import `kernel_neon_begin`/`kernel_neon_end`; `mhal.ko` has `MHAL_NEON_VENC_ACCMAP`. These modules load on the stock kernel, so it has `CONFIG_KERNEL_MODE_NEON=y` |
| Kernel | `mhal.ko` `.modinfo` | `vermagic=4.9.84 SMP preempt mod_unload ARMv7 thumb2 p2v8` (SMP, Thumb-2 kernel, no modversions) |
| Kernel image | `kernel.es` | uImage, compression type 9 (SigmaStar "MZ", U-Boot string `MZ: uncompressed size=0x%x`); not decompressed here, so its DTB was not read |
| Board device tree (same SDK customer) | OpenIPC `linux` branch `sigmastar-infinity6e`, `arch/arm/boot/dts/infinity6e-cardv-banya-DR0011.dts` + `infinity6e.dtsi` | `mhal.ko` was built under `I6x_Series/Customer/Dr0011/sdk`; the DTS is "INFINITY6E BANYA-DR0011": two `cpu` nodes, `compatible = "arm,cortex-a7"`, `clock-frequency = <1000000000>`, `sstar,infinity-cpufreq` |
| Same family, real boot log | [gist: MC800S camera, INFINITY6E SSC012B, 4.9.84](https://gist.github.com/Python1320/121b98d3573831c61ab9fd52484b20ba) | `CPU: ARMv7 Processor [410fc075] revision 5` (Cortex-A7 r0p5), `CPU: div instructions available: patching division code`, `VFP support v0.3: implementor 41 architecture 2 part 30 variant 7 rev 5`, `armv7_cortex_a7 PMU`, 2 CPUs, `[ms_cpufreq_init] Current clk=796917760` |
| Vendor kernel config (same SDK) | OpenIPC `arch/arm/configs/infinity6e_spinand_defconfig` | `CONFIG_VFP=y`, `CONFIG_VFPv3=y`, `CONFIG_NEON=y`, `CONFIG_KERNEL_MODE_NEON=y`, `CONFIG_THUMB2_KERNEL=y`, `CONFIG_ARM_PATCH_IDIV=y`, `CONFIG_SMP=y`, `CONFIG_PREEMPT=y`, `CONFIG_HZ=100`, `CONFIG_CPU_FREQ_DEFAULT_GOV_ONDEMAND=y`, `CONFIG_MS_CRYPTO=y` |

Conclusion: very probably 2× Cortex-A7 with VFPv4-D32 and NEON, hardware integer divide, about
1 GHz under the ondemand governor. Two things are inferred, not seen: that the ADAS and ISP code
paths above actually execute on this unit (they would die with SIGILL otherwise), and that the
A800S board matches DR0011. On Cortex-A7 the FPU is optional and NEON is optional; with NEON the
FPU has 32 D registers, so D16–D31 in always-running ISP code points to NEON being present.

Also found: the SoC has an AES/SHA-256 DMA engine (`aesdma`, `sstar,infinity-aes`; OpenIPC
`drivers/sstar/crypto/mdrv_aes.c`, `mdrv_sha.c`: AES ECB/CBC/CTR and SHA-256 through the kernel
crypto API, user space only through the vendor `cryptodev` module). The stock userland has no
`cryptodev.ko` or `/dev/crypto` user. Relevant to S7 and to incident hashing (see §3), not used yet.

### What Phase 0 must confirm

From the `info` output Phase 0 already collects (`cpuinfo`, `dmesg`, cpufreq):

- `/proc/cpuinfo`: `CPU implementer 0x41`, `CPU part 0xc07` (Cortex-A7), two `processor` entries,
  and `Features` containing `neon vfpv4 idiva idivt vfpd32` (plus `vfp vfpv3 tls`).
- `dmesg`: `CPU: div instructions available`, `VFP support v0.3: … part 30 variant 7`, `Brought up 2 CPUs`.
- cpufreq: `scaling_available_frequencies`, governor, and the clock while recording.

Not collected yet, worth adding to `phase0.sh info` (proposal; this work did not change it):
`cat /proc/crypto` (is the `infinity` AES/SHA driver registered?), `ls -R /proc/device-tree` and
`cat /proc/device-tree/model` (the real board DTS), `cat /proc/self/auxv | od -t x4` (AT_HWCAP).
`tools/bench` prints `AT_HWCAP` decoded (`dtt-bench info`).

### Gating NEON

A binary built with NEON dies with SIGILL on a CPU without it (shown under qemu: every workload of
the `cortex-a7` build fails with `-cpu cortex-a7,neon=off,vfp-d32=off`; the baseline build runs).
The camera has one SoC, so a single switch after Phase 0 is enough. Options:

1. **Build matrix (recommended, applied).** Default stays the Rust target baseline (`+v7,+vfp3d16,+thumb2`,
   no NEON). After Phase 0 shows the four flags, set `-C target-cpu=cortex-a7` in
   `.cargo/config.toml` for `armv7-unknown-linux-musleabihf`. `tools/bench/bench.sh` already
   shows the check: it runs the NEON build only when `Features` lists `neon vfpv4 idiva vfpd32`.
2. **Runtime check in the launcher.** The autorun/init script greps `/proc/cpuinfo` and starts the
   NEON or baseline binary. Doubles the shipped binaries; only worth it if a different SoC appears.
3. **`AT_HWCAP` inside the program.** Not safe for whole-program flags: the compiler may emit NEON
   before the check runs. Only useful for hand-dispatched kernels (none of our crates has an
   armv7 NEON path).

Stable Rust 1.100 has no way to get Cortex-A7 scheduling and VFPv4 without NEON:
`-C target-feature=-neon,-d32` (and `+vfp4`, `+neon`) are unstable on ARM; rustc warns that they
"will become a hard error in a future release". Every A-profile `target-cpu` with VFPv4 in LLVM
(`cortex-a5`, `cortex-a7`, `cortex-a15`, `cortex-a17`, `krait`) also enables NEON. So the choice
is all or nothing.

## 2. Method

- QEMU 11.1.4 (latest stable on download.qemu.org, 18 Dec 2026), `arm-linux-user` built with
  `--enable-plugins`, `tests/tcg/plugins/libinsn.so` (inline counting), in a Debian bookworm
  container on the arm64 Mac. Baseline builds run with `-cpu cortex-a7,neon=off,vfp-d32=off`,
  NEON builds with `-cpu cortex-a7`.
- Instructions per operation = (instructions of `dtt-bench count NAME N` − instructions of
  `count NAME N --setup-only`) / N. Repeated runs of the same binary agree within 30 instructions per operation
  (random nonces and keys change the count slightly).
- Each variant builds `dtt-bench` and `camweb` together with `--locked` for
  `armv7-unknown-linux-musleabihf`, linker `rust-lld`, a separate target directory, the profile
  changed with `cargo --config` and RUSTFLAGS only for the target.
- Instructions are not cycles. Cortex-A7 is in-order with limited dual issue; for this scalar
  integer code I assume 1.0–1.5 cycles per instruction and 1.0 GHz (the DTS value). The camera
  run of `tools/bench` replaces these estimates.
- Bitrate assumption for S7 and hashing: 4K front + 1080p rear = 60–80 Mbit/s = 7.5–10 MB/s
  written. Budget: PLAN §7 "our services under 15% CPU", measured as % of all cores (PHASE0.md
  step 6), so 15% = 0.3 of one core on a dual core.

## 3. Rust on the camera

### Results

Instructions per operation for the baseline profile (`z` = the workspace profile before this
change), and the change for every other variant. camweb size is the stripped static binary.

| Variant | camweb bytes | Δ size | hmac-verify | pair-camera | ed25519-sign | ed25519-verify | sha256-4m | chacha20poly1305-4m | fmp4-relay (1 MiB) |
|---|---|---|---|---|---|---|---|---|---|
| `z` (was) | 1,686,564 | | 47,780 | 7,269,988 | 954,144 | 1,754,976 | 154,930,246 | 427,038,118 | 4,579,843 |
| `opt-level = "s"` | 1,878,364 | +11.4% | −21% | −11% | −8% | −10% | −4% | −60% | −4% |
| `opt-level = 2` | 2,283,548 | +35.4% | −26% | −16% | −13% | −15% | −4% | −63% | −28% |
| `opt-level = 3` | 2,387,652 | +41.6% | −28% | −16% | −13% | −15% | −4% | −64% | −28% |
| `z`, thin LTO | 1,853,404 | +9.9% | +5% | +12% | +6% | +11% | 0% | +24% | +2% |
| `z`, no LTO | 1,890,776 | +12.1% | +8% | +10% | +7% | +11% | 0% | +58% | +3% |
| `3`, thin LTO | 2,507,972 | +48.7% | −27% | −16% | −13% | −15% | −4% | −63% | −27% |
| **`z` + crypto crates at 3 (applied)** | **1,717,588** | **+1.8%** | **−2%** | **−16%** | **−13%** | **−15%** | **−4%** | **0%** | **0%** |
| `z` + crypto crates at 2 | 1,713,956 | +1.6% | −2% | −15% | −12% | −15% | −4% | 0% | 0% |
| `s` + crypto crates at 3 | 1,909,092 | +13.2% | −21% | −16% | −13% | −15% | −4% | −60% | −4% |
| `z` + crypto at 3 + `dtt-core` at 3 | 1,768,020 | +4.8% | −22% | −16% | −13% | −14% | −4% | −1% | 0% |
| … + caller (`dtt-bench`) at 3 | (camweb unchanged) | | −28% | −16% | −13% | −15% | −4% | −64% | −4% |
| `z` + crypto at 3, `--icf=all` (lld) | 1,696,332 | +0.6% | −1% | −16% | −13% | −14% | −4% | −1% | 0% |
| `z`, curve25519 `bits="64"` | 1,696,908 | +0.6% | +1% | −3% | +1% | −1% | 0% | 0% | 0% |
| `z`, curve25519 `backend="fiat"` | 1,687,644 | +0.1% | +1% | −4% | +1% | −6% | 0% | 0% | 0% |
| `z` + crypto at 3, fiat | 1,715,740 | +1.7% | −1% | −14% | −9% | −15% | −4% | −1% | 0% |
| `z`, dlmalloc 0.2.14 | (bench only) | | 0% | 0% | 0% | 0% | 0% | −3% | −1% |
| `z`, rlsf 0.2.3 (TLSF) | (bench only) | | +1% | 0% | 0% | 0% | 0% | 0% | −5% |
| `z`, `target-cpu=cortex-a7` | 1,679,756 | −0.4% | −3% | 0% | 0% | 0% | 0% | −1% | 0% |
| `z` + crypto at 3, `cortex-a7` | 1,711,580 | +1.5% | −5% | −16% | −13% | −14% | −4% | −1% | 0% |
| `3`, `cortex-a7` | 2,423,468 | +43.7% | −31% | −23% | −22% | −16% | −4% | −73% | −28% |
| crypto + `dtt-core` + caller at 3, `cortex-a7` | 1,762,364 | +4.5% | −30% | −23% | −22% | −16% | −4% | −73% | −4% |

Findings:

- **Fat LTO and one codegen unit are right.** Thin LTO and no LTO are both larger and slower.
- **Per-crate `opt-level` works for non-generic code only.** It reaches SHA-256's compression
  function and the curve arithmetic (pairing, Ed25519), but not ChaCha20-Poly1305 or HMAC, which
  are generic and compiled in the calling crate at the caller's level. ChaCha20-Poly1305 drops
  64% only when the calling crate is at opt-level 3.
- **curve25519-dalek backend:** the default 32-bit serial backend at opt-level 3 is best; `fiat`
  and `bits="64"` add nothing once the crate is at 3. No change.
- **NEON** (`cortex-a7`) matters only for code compiled at 2/3, where LLVM vectorises:
  ChaCha20-Poly1305 −26% on top of opt-level 3, pairing −9%. At `z` it gains nothing. None of the
  RustCrypto crates has an armv7 NEON path (`chacha20` 0.10 has NEON only for aarch64, `sha2` has
  no ARMv7 backend, `poly1305` none), so the gain is autovectorisation only.
- **ICF** (`-C link-arg=--icf=all`): −21 KB on camweb but +61 KB on the bench binary, and it can
  break code that compares function addresses. Not adopted.
- **Allocator:** no CPU case. User-space instruction differences are ≤5% on the
  allocation-heavy relay and nil elsewhere. qemu does not count kernel time (musl's malloc
  `mmap`s large blocks and unmaps them on free, so each 4 MiB buffer costs page faults), so the
  camera run is the real test. For now: keep musl's allocator, and reuse large buffers in
  `recorderd` instead of allocating per fragment. Rust-only candidates if the camera shows a cost:
  `dlmalloc` 0.2.14 and `rlsf` 0.2.3 (both MIT/Apache-2.0; `mimalloc`, `jemalloc`, `snmalloc` need a
  C/C++ cross compiler).
- `ring` was not considered (licence).

### What it means for the budget

Assumed 1.0 GHz, 1.0–1.5 cycles per instruction; "core" = one of two.

| Work | Instructions | Estimate | Budget view |
|---|---|---|---|
| Verify one signed request (applied profile) | 46,800 | 47–70 µs | 50 requests/s: 0.2–0.4% of a core. Negligible |
| Live relay, 4 Mbit/s viewer | 4.58 M per MiB | 2.3 M instructions/s | 0.2–0.3% of a core per viewer (user space; socket writes not counted) |
| Pairing, camera side | 6.1 M | 6–9 ms | Once per phone |
| Ed25519 sign / verify | 0.83 M / 1.50 M | 0.8–1.3 / 1.5–2.3 ms | Per manifest; negligible |
| SHA-256 of everything written | 35.5 per byte | 60/80 Mbit/s: 27–40% / 36–53% of a core | One pass only |
| Incident manifest as written (`ManifestBuilder`: fragment hash + file hash) | 71 per byte | 60/80 Mbit/s: 53–80% / 71–107% of a core = 27–53% of the CPU | **Over the 15% budget while an event clip is hashed** |
| S7 ChaCha20-Poly1305, caller at `z` | 102 per byte | 77–153% of a core | Not feasible |
| S7, caller at opt-level 3 | 37 per byte | 28–56% of a core = 14–28% of the CPU | At or over budget |
| S7, opt-level 3 + NEON | 27.6 per byte | 21–41% of a core = 10–21% of the CPU | At or over budget |

Consequences for the plan (for the coordinator, not changed here):

- **Incident hashing at full rate is the largest CPU cost found.** `ManifestBuilder::add_fragment`
  hashes every byte twice (fragment hash and whole-file hash, API.md §8). During an event both
  clips are hashed as written. Options: accept the burst for the length of an event clip; hash in
  the background at low priority (the "catch_up" path) instead of as written; change the format
  so the whole-file hash is derived from the fragment hashes (contract change, one pass); or use
  the SoC's SHA-256 engine (needs the vendor `cryptodev` module or our own kernel, Phase 5).
- **S7 costs 10–28% of the CPU in software** even with opt-level 3 and NEON. "No AES instructions"
  is true for the CPU, but the SoC has an AES DMA engine (ECB/CBC/CTR) worth measuring before S7
  is decided. If S7 stays ChaCha20, the encrypting crate must be at opt-level 3, and NEON helps.

### Other options checked

| Option | Effect | Risk | Recommendation |
|---|---|---|---|
| `panic = "abort"` | already on | none | keep |
| `strip = true` | already on | symbols for crash analysis are lost | keep; keep unstripped copies with releases if debugging needs them |
| `codegen-units = 1` | already on; part of the fat-LTO result above | slower builds | keep |
| PGO (`-Cprofile-generate`) | **cannot build**: `can't find crate for profiler_builtins` (1.100.1 ships no profiler runtime for `armv7-unknown-linux-musleabihf`; it does for the Android targets) | — | Not possible on stable. With nightly `-Z build-std` the profile could be collected under qemu-user (counts are per instruction, so emulation gives valid profiles): build with `-Cprofile-generate`, run the bench or a camweb load under `qemu-arm`, `llvm-profdata merge`, rebuild with `-Cprofile-use`. Revisit only if the CPU budget is tight |
| `-Z build-std=std,panic_abort -Z build-std-features=panic_immediate_abort` | not measured (nightly) | nightly toolchain; panics give no message | Not adopted: stable-only policy. Typical saving is the panic/formatting machinery, a few hundred KB on a binary this size |
| `opt-level = "s"` workspace-wide | +11% size; requests −21%, ChaCha −60% | none | Not needed for camweb (its hot paths are negligible); revisit per crate (`recorderd`) |

## 4. Android

### APK sizes (unsigned, `dtt.camera=fake` unless noted)

| APK | Before | After | Notes |
|---|---|---|---|
| full debug | 91,619,174 | 91,701,094 | not minified; +82 KB from the larger dtt-core libraries |
| live debug | 51,324,963 | 51,325,179 | |
| full release | 80,156,858 | **46,179,391** | dex 37.9 → 4.9 MB; with `-Pdtt.camera=core` 46,212,159 |
| live release | 39,864,299 | **2,470,089** | dex 1.9 MB, no native libraries |

What is left in the full APK is native code, stored uncompressed and 16 KB aligned so it can be
mapped in place: 40.2 MB, of which MapLibre is 36.4 MB (x86_64 13.7, arm64 13.1, armeabi-v7a 9.6),
dtt-core 3.4 MB and JNA 0.4 MB. x86_64 alone is 15.2 MB and exists only for the emulator and
x86 Chromebooks. Proposal for the owner (D16): release APKs without x86_64
(`buildTypes.release.ndk.abiFilters` = arm64-v8a, armeabi-v7a; about 31 MB), or per-ABI APKs
(`splits.abi`; arm64 about 20 MB) at the cost of more files per release.

### R8 (applied)

`phone/build.gradle.kts` release: `isMinifyEnabled = true`, `isShrinkResources = true`,
`proguard-android-optimize.txt` + `phone/proguard-rules.pro`. R8 runs in full mode (the AGP 9
default; `android.enableR8.fullMode` is not set).

Keep rules:

- `core-bridge/consumer-rules.pro` (applied to any app that minifies with core-bridge): keep
  `com.sun.jna.**`, classes implementing JNA interfaces and `uniffi.dtt_core.**`, and
  `-keepattributes RuntimeVisibleAnnotations,AnnotationDefault`. JNA binds native functions by
  method name, reads `Structure` fields by the names in `@Structure.FieldOrder`, and calls
  callbacks by reflection; JNA ships no rules.
- `phone/proguard-rules.pro`: keep Navigation 3 `NavKey` classes (back stack saved through
  kotlinx.serialization), and `SourceFile,LineNumberTable` for readable stack traces (keep each
  release's `mapping.txt`).
- MapLibre, the Car App Library, Glance and kotlinx.serialization ship their own rules; Media3 and
  Compose need none beyond theirs.

Result in the mapping: 434 `uniffi.*` classes, none renamed; JNA kept (one R8 synthetic lambda
renamed); 477 of 497 app classes renamed.

**JVM check of the UniFFI/JNA path after R8.** No phone, so R8 (9.5.29, from AGP's `builder`
jar) was run in class-file mode, full mode, over core-bridge's release classes, the UniFFI
bindings, the camera module and desktop JNA 5.17.0, with `consumer-rules.pro` plus a keep for the
test-facing `dtt.a800s.core`/`dtt.a800s.camera` API. Then the existing TestNG host tests ran
against the R8 output with the host `libdtt_core.dylib` and camweb in mock mode:
`CoreHostSmokeTest` 6/6 and `CoreCamwebTest` 11/11 pass (twice). Without the `-keepattributes`
line, all 6 host smoke tests fail with `Structure.getFieldOrder() on class
uniffi.dtt_core.RustBuffer$ByValue does not provide enough names`. (The app build happened to be
safe without it because `proguard-android-optimize.txt` and MapLibre keep `*Annotation*`; the
consumer rule removes that dependency.) Not covered: Android-only code paths (`SystemCleaner`,
`android_setsocknetwork`), Media3, Car App Library and Compose at run time. **The release APK
itself has not run on a device.**

The check, from `app/` after `./gradlew :core-bridge:compileReleaseKotlin
:core-bridge:compileDebugUnitTestKotlin :camera:jar` and a host `cargo build -p camweb` +
`./gradlew :core-bridge:buildCoreHost`:

```sh
R8=$(ls ~/.gradle/caches/modules-2/files-2.1/com.android.tools.build/builder/9.5.3/*/builder-9.5.3.jar)
# inputs: core-bridge release classes (zipped), camera.jar, desktop jna-5.17.0.jar
# libraries: $JAVA_HOME, platforms/android-37*/android.jar, kotlin-stdlib, coroutines,
#            serialization core/json, androidx annotation (from the unit-test classpath)
java -cp $R8 com.android.tools.r8.R8 --classfile --release --output r8out.jar \
  --lib $JAVA_HOME --lib $ANDROID_JAR --lib <each library jar> \
  --pg-conf core-bridge/consumer-rules.pro --pg-conf keep-test-entry.pro \
  corebridge.jar camera/build/libs/camera.jar jna-5.17.0.jar
# keep-test-entry.pro: -keep class dtt.a800s.core.** { *; }  -keep class dtt.a800s.camera.** { *; }
# run: test classes + r8out.jar + JNA's non-class resources (libjnidispatch) + the unit-test
#      classpath's library jars and mockable android.jar
java -Djna.library.path=../target/debug -Ddtt.camweb.bin=../target/debug/camweb -cp <that> \
  org.testng.TestNG -testclass dtt.a800s.core.CoreHostSmokeTest,dtt.a800s.core.CoreCamwebTest
```

### Baseline profiles

- The release APK already carries `assets/dexopt/baseline.prof` (9.3 KB after R8) merged from the
  libraries' own profiles (Compose, Material 3, Navigation, …). On a GitHub install there are no
  Play cloud profiles; `androidx.profileinstaller` writes this profile for ART on first start, and
  it is used at the next background dexopt. Compose already pulled profileinstaller 1.4.0; the app
  now declares 1.4.1 (latest stable).
- An **app-specific** profile (our startup path, Home, Library scrolling) needs a phone. The usual
  tool, Macrobenchmark's `BaselineProfileRule` (`androidx.benchmark:benchmark-macro-junit4` 1.5.0,
  Gradle plugin `androidx.baselineprofile` 1.5.0), runs as an instrumentation test on
  `AndroidJUnitRunner` and needs JUnit 4, which is EPL-1.0 and banned here. So no module was
  added. Two routes for the owner:
  1. Approve a test-only JUnit 4 exception for a `:baselineprofile` module (`com.android.test`,
     never shipped): `plugins { id("com.android.test"); id("androidx.baselineprofile") }`,
     `targetProjectPath = ":phone"`, a `BaselineProfileRule` test that starts `dtt.a800s`, opens
     Home, Library and Trips and scrolls; `:phone` gets `id("androidx.baselineprofile")` and
     `baselineProfile(project(":baselineprofile"))`. Generate with
     `./gradlew :phone:generateFullReleaseBaselineProfile` on a connected phone or emulator; the
     result lands in `phone/src/fullRelease/generated/baselineProfiles/` and is committed.
  2. No JUnit: on a debuggable or rooted test phone, install the release APK, use the app, then
     `adb shell cmd package compile -f -m speed-profile dtt.a800s`, pull
     `/data/misc/profiles/cur/0/dtt.a800s/primary.prof` and convert it with `profgen` (Android
     SDK cmdline-tools) against the release APK and its `mapping.txt` into
     `phone/src/main/baseline-prof.txt`.
  Either way, measure before and after (cold start, `adb shell am start -W`), since the library
  profiles already cover most of Compose.

### Kotlin and Compose compiler options

- Compose source information: Compose's own R8 rules strip `sourceInformation*` calls from
  release builds; nothing to set.
- `-Xno-param-assertions`, `-Xno-call-assertions`, `-Xno-receiver-assertions`: would remove the
  Kotlin null checks at Java boundaries (small dex and time saving) but move NPEs away from their
  cause. Not adopted, not measured.
- Strong skipping is the default in the Kotlin 2.5 Compose compiler.

### dtt-core for Android

| Option | arm64-v8a | armeabi-v7a | x86_64 | Notes |
|---|---|---|---|---|
| `z` (was) | 1,143,512 | 874,412 | 1,374,352 | |
| **`z` + crypto at 3 (applied, same workspace profile)** | **1,164,736** | **898,252** | **1,397,336** | +21 to +24 KB |
| `opt-level = "s"` | 1,252,584 | 975,228 | 1,450,120 | |
| `opt-level = 3` | 1,478,184 | 1,110,756 | 1,772,064 | |

- `aarch64-linux-android` defaults to `+v8a,+neon`: the ARMv8.0 baseline every arm64 Android phone
  has. The SHA-2/AES extensions and LSE atomics (v8.1) are not guaranteed, so no `target-cpu`
  change. `sha2` already detects the SHA-2 extension at run time (`cpufeatures`, `getauxval`);
  `chacha20` uses its NEON backend on aarch64 (compile time, NEON is baseline).
- `armv7-linux-androideabi` defaults to VFPv3-D16 without NEON; Rust's `thumbv7neon-linux-androideabi`
  would add NEON (all armeabi-v7a phones at API 29 have it), but needs cargo-ndk target changes for
  a phone-side cost that does not matter. Not adopted.
- PGO would be possible for Android (the profiler runtime ships for the Android targets) but needs
  a device; the phone-side Rust work is not CPU-bound. Not pursued.

## 5. Phase 5 kernel (D6), research only

- **Source exists.** OpenIPC `linux`, branch `sigmastar-infinity6e` (GPL; README lists it for
  ssc30kq, ssc338q): `VERSION = 4`, `PATCHLEVEL = 9`, `SUBLEVEL = 84`, imported from the SigmaStar
  SDK as `0000-infinity6e-kernel-4.9.84.patch` (2023-06-27), still maintained (last commit 12 Dec 2026,
  `cd1f3ad`). It contains `arch/arm/boot/dts/infinity6e-cardv-banya-DR0011.dts`, the dash-cam board of
  the SDK customer `Dr0011` that the stock `mhal.ko` was built for.
- **Config.** 45 `infinity6e_*_defconfig` files; the SPI-NAND ones (`infinity6e_spinand_defconfig`,
  `infinity6e_ssc012b_s01a_spinand_defconfig`) match what the stock modules imply: SMP, PREEMPT,
  Thumb-2 kernel, `p2v8`, `CONFIG_VFP/VFPv3/NEON/KERNEL_MODE_NEON=y`, `ARM_PATCH_IDIV=y`,
  `CC_OPTIMIZE_FOR_SIZE`, `HZ=100`, ondemand cpufreq, `MS_CRYPTO=y` (AES/SHA engine),
  `IKCONFIG` off (so the stock camera has no `/proc/config.gz`). OpenIPC's own build uses
  `infinity6e-ssc012b.config` from `OpenIPC/firmware` (`br-ext-chip-sigmastar/board/infinity6e/`).
- **Toolchain.** SigmaStar's kernels were built with GCC 9.1.0 (boot log above); the stock userland
  is glibc 2.30. OpenIPC builds with its own `arm-openipc-linux-gnueabihf` (Buildroot,
  `BR2_cortex_a7`, `BR2_ARM_FPU_NEON_VFPV4`, Thumb-2, glibc, kernel headers 4.9), from
  `ssc338q_ultimate_defconfig`. The kernel needs a C cross compiler; ours does not exist yet
  (everything else is Rust with rust-lld).
- **NEON/VFP kernel options to keep:** `CONFIG_VFP`, `CONFIG_VFPv3`, `CONFIG_NEON`,
  `CONFIG_KERNEL_MODE_NEON` (the closed `mhal.ko` and `mi_ldc.ko` import `kernel_neon_begin`),
  `CONFIG_ARM_PATCH_IDIV`. Optional: `CONFIG_CRYPTO_USER_API_HASH/SKCIPHER` (AF_ALG) or the vendor
  `cryptodev` to reach the AES/SHA engine from user space.
- **Constraints.** The closed modules (`mhal.ko`, `mi_*.ko`, sensor drivers, `ssv6x5x.ko`) carry
  `vermagic=4.9.84 SMP preempt mod_unload ARMv7 thumb2 p2v8` without modversions: a rebuilt kernel
  must match that string and the struct layouts those modules were compiled against, so the config
  must stay close to SigmaStar's. The stock image uses SigmaStar's `MZ` compression (uImage type 9);
  the stock U-Boot also has gzip, LZMA and XZ (`XZ: uncompressed size`), and OpenIPC ships XZ
  uImages, which should boot (to test). The KERNEL slot is 4 MiB but `bootcmd` reads 2.25 MiB
  (PLAN §4).
- **Board DTS.** Start from `infinity6e-cardv-banya-DR0011.dts` and correct it against the A800S's
  live `/proc/device-tree` (Phase 0 addition above). The DR0011 DTS gives 96 MB of RAM and
  `LX_MEM=0x3ee0000`; the A800S's real values come from its U-Boot env and `/proc/cmdline`.
- **Effort (estimate).** Building the kernel: a day or two (OpenIPC branch, a defconfig, a cross
  GCC from OpenIPC's toolchain release). Booting it on the A800S with every closed module loading,
  both cameras, Wi-Fi, PMU and display working: weeks of owner-in-the-loop testing over the SD
  recovery path, with Phase 0's backup and `/proc/device-tree` as the reference.

## 6. Reproduce

```sh
tools/bench/build.sh                                   # camera binaries
cargo run --release -p dtt-bench -- run                # host sanity run
# qemu with plugins (Debian bookworm, arm64 host):
./configure --target-list=arm-linux-user --enable-plugins --disable-docs && make -j
qemu-arm -cpu cortex-a7,neon=off,vfp-d32=off -plugin build/tests/tcg/plugins/libinsn.so,inline=on \
  -d plugin dtt-bench-z count chacha20poly1305-4m 1
# variants: CARGO_TARGET_DIR per variant, e.g.
cargo build --release --locked --target armv7-unknown-linux-musleabihf -p dtt-bench -p camweb \
  --config 'profile.release.opt-level=3'
CARGO_TARGET_ARMV7_UNKNOWN_LINUX_MUSLEABIHF_RUSTFLAGS='--cfg curve25519_dalek_backend="fiat"' cargo build …
```
