# dtt_flash_cpu: writes to the internal flash cost no frames

Our own kernel module for the stock 4.9.84 kernel of the A800S, GPL-2.0 ([COPYING](COPYING)). It runs every write and erase of the internal flash on CPU 1.

In every image. `rcS` loads it before anything writes to the flash; it stays loaded until the reboot. The camera works without it, as before.

## Why

Now and then one frame was missing from both front streams at once: in the first seconds of a boot, when the phone connected for the first time, and about every 20 minutes (docs/CAMERA-ISSUES.md R21). Those are the moments when something saves a file on `/data`. All interrupts of the picture path (VIF, ISP, VPE, VENC) are handled on CPU 0, and a frame can be left out when the stock flash driver writes or erases there.

Owner's camera, 22 Dec 2026, image fw-9900d70, recording 4K. One run is 20 times: write 256 KB to `/data`, `fsync`, remove, `fsync` the directory.

| UBI and UBIFS threads on | Writing program on | Frames lost |
|---|---|---|
| CPU 0 | CPU 0 | 8, 9 |
| either | either | 9 |
| CPU 1 | CPU 0 | 5 |
| CPU 0 | CPU 1 | 3 |
| CPU 1 | CPU 1 | 0, 0, 0 |

Reading about 30 MB of flash on CPU 0 lost none, so reads are left alone. What the driver does while it writes that a frame cannot wait for is not known: its source is not public.

With the module, both pinned nowhere or the program on CPU 0: 0 lost in four runs; switched off in between: 9 and 8. A run takes as long as without it.

## What it does

The `_write`, `_write_oob` and `_erase` of the flash chip's `mtd_info` become ours. They hand the call, with the same arguments, to a work queue on CPU 1 and sleep until the stock function has returned there. That covers everything: UBIFS, UBI's own thread, `fw_setenv`, slot updates.

- **The chip, not its partitions.** `mtd_erase_callback()` compares the partition's `_erase` with `part_erase` to turn the address back into the partition's own.
- **Only on a kernel it knows.** It loads only if every partition's functions are `part_write` and `part_erase`, all lead to one NAND chip, and that chip's functions are `nand_write`, `nand_write_oob` and `nand_erase`. The structure offsets are from the disassembly of the stock kernel's `part_write`, `part_erase`, `part_write_oob`, `mtd_write` and `mtd_erase_callback`, and are checked when it is compiled.
- **Not touched:** reads, marking a block bad, and the write in a kernel panic.
- **No unloading:** a caller may be about to enter one of our functions. `echo 0 > /sys/module/dtt_flash_cpu/parameters/enabled` passes everything straight on; `writes` and `erases` there count what it did.

## Build

```sh
./build.sh             # Docker; replaces dtt_flash_cpu.ko
./build.sh --verify    # builds and compares with the .ko that is here
```

As for [dtt_i2c_sleep](../dtt_i2c_sleep/README.md) "Build": the `.ko` is in the repository and carries the hash of its source (`source-id`), and `post-build.sh` refuses one that is older.

## Checks

| Check | Command | Result (23 Dec 2026) |
|---|---|---|
| What the module loader compares, and the imports | `python3 check.py dtt_flash_cpu.ko` (build.sh runs it) | 6 of 6 |
| Four threads write, erase and read a simulated chip on a real 4.9.84 kernel, SMP and preemptible, in QEMU: raw, through UBIFS, after a new mount; the module loads while the chip is busy and is switched on and off | `test/run.sh` | all data right, 8,320 writes and 305 erases by the module |
| Lost frames on the camera | above | 0 with it |

## GPL

`os/README.md` "Our kernel modules".
