# dtt_vstage: video to the card without the processor

Our own kernel module for the stock 4.9.84 kernel of the A800S, GPL-2.0 ([COPYING](COPYING)). It lets recorderd move the main video with the chip's copy engine and write it to the card with `O_DIRECT` behind the end of a file (recorderd/README.md "Direct card writing").

In every image. `dtt-recorderd` loads it before recorderd unless `/data/recorder` has `card_io=cached`. It stays loaded until the reboot. A release's `sources.tar` must have its source (os/README.md "Our kernel modules").

## What it does

`/dev/dtt_vstage`, root only, one user at a time; [dtt_vstage.h](dtt_vstage.h) has the calls.

| Call | What |
|---|---|
| `mmap` | the module's memory: up to 48 blocks of 1 MiB, each contiguous (`blocks=` 8 to 64; fewer if memory is short, at least 8) |
| `VS_COPY` | copies into a block, out of the media memory (an address as MI gives it) or out of another block, with the kernel's own `msys_dma_copy`; the caller sleeps |
| `VS_FATCHECK` | called twice on a new file, empty and with 4096 bytes: proves that the driver keeps `mmu_private` where this module looks for it. Without it the next two refuse |
| `VS_PREALLOC` | clusters behind a file's end; its size stays |
| `VS_RAISE` | lets one direct write end at `upto`, inside the file's clusters |

- **Copies.** Media memory is only read, and only if every page of it is reserved: not Linux's own. A copy between blocks is complete when its last 16 bytes are there. A copy out of the media memory is not checked here: recorderd compares both ends of each piece with the encoder's bytes.
- **Signals.** `msys_dma_copy` waits with `down_interruptible` and ignores the result. A signal would leave its semaphore one ahead and every later copy would return one copy early, 70mai's too. They are blocked for the time of a copy.
- **vfat.** `fat_direct_IO` refuses a write past `mmu_private`. 70mai's `fallocate(KEEP_SIZE)` also moves the file's size, unlike kernel.org's: `VS_PREALLOC` puts the size back. No FAT entry or cluster number is touched here; allocation is `fat.ko`'s alone. Before the first use the machine code of both functions is compared with the camera's, so another `fat.ko` is refused.
- **Giving up.** If an aligned copy does not finish in 200 ms there are no more copies, and its memory is never freed. If the sizes of a file are not as expected there are no more `PREALLOC` and `RAISE`. recorderd then writes as it does without the module.
- **After a power cut** a file can own clusters behind its end. recorderd's card recovery frees them.

## Build

```sh
sh build.sh             # Docker; replaces dtt_vstage.ko
sh build.sh --verify    # builds and compares with the .ko that is here
```

As for [dtt_i2c_sleep](../dtt_i2c_sleep/README.md) "Build": the `.ko` is in the repository and carries the hash of its source (`source-id`). [stock.symvers](stock.symvers) has the stock kernel's exports. `check_layouts()` compares the structure offsets with those in the disassembly of the stock kernel and `fat.ko`; [check.py](check.py) compares what the module loader looks at.

## Checks

With a bench program (`perf/vstage-bench`, not in the repository) on the module before the copy out of the media memory was added, 22 Dec 2026:

| Where | What | Result |
|---|---|---|
| Camera | 16,259 copies of every size and alignment | 0 wrong, 0 early returns |
| Camera | a frame of 150 KiB, CPU time | 129 µs by the engine, 453 µs by the processor |
| Camera | 4.5 MB/s for 30 s beside the running recorder, CPU time of the writing thread | 62.4 ms/s through the page cache, 11.3 ms/s directly, copies included; every byte read back right; no frame lost |
| QEMU, the camera's `fat.ko` | copies, direct writes, wrong use, a full card | as expected |
| QEMU, the same | power cut 14, 17 and 21 s into the run | 33, 98 and 163 MiB right, no stale bytes, no lost cluster, both FATs equal |

What recorderd does with it on the camera: docs/RECORDERD-VALIDATION.md V35.

## GPL

GPL-2.0, unlike the rest of the repository. Whoever gets the `.ko` must get its source, build files and licence, which are all in this directory (os/README.md "Our kernel modules").
